use super::*;
use crate::edit::Cmd;
use crate::session::tests::Area;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source};
use std::fs;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use windows::Win32::Foundation::HWND;

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}

fn named(a: &mut App, dir: &Area, name: &str) -> PathBuf {
    if !a.tab().buf.is_blank() {
        a.new_tab();
    }
    let path = dir.0.join(name);
    fs::write(&path, b"initial").unwrap();
    let t = a.tab_mut();
    let src = Source::from_bytes(b"initial".to_vec(), Enc::Utf8);
    t.reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
    t.buf.path = Some(path.clone());
    t.buf.stamp = Some(Stamp::of_path(&path).unwrap());
    t.buf.doc.edit(0, 7, b"edited", 0, EditKind::Single);
    path
}

fn bytes(t: &Tab) -> Vec<u8> {
    let s = t.buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

fn rejected(a: &mut App, why: &str) {
    let Ask::Error(message) = a.modals.pop_front().expect("rejection").ask else { panic!("expected {why}") };
    assert!(message.contains(why), "expected {why} in {message}");
}

#[test]
fn background_save_keeps_its_exact_undo_boundary() {
    let _one = posted_alone();
    for save_as in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let original = named(&mut a, &dir, "original.txt");
        let path = if save_as { dir.0.join("new.txt") } else { original.clone() };
        let insert = |a: &mut App, text: &str| a.push(Cmd::Insert(text.into(), EditKind::Typing));
        insert(&mut a, "甲");
        insert(&mut a, "乙");
        let id = a.tab().buf.doc.revision();
        a.save(a.id(), save_as.then(|| path.clone()), false);
        assert!(a.tab().buf.writing());
        // No window dispatches the reply before run_posted. The test
        // controls the order even when the actual write is very fast.
        insert(&mut a, "丙");
        run_posted(&mut a, |a| !a.tab().buf.writing());
        insert(&mut a, "丁");
        assert!(a.modals.is_empty() && a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
        assert_eq!(bytes(a.tab()), "甲乙丙丁edited".as_bytes());
        let disk = fs::read(&path).unwrap();
        assert_eq!(disk, "甲乙edited".as_bytes());
        let saved = a.tab().buf.doc.saved_snapshot().unwrap();
        assert_eq!(saved.read(0, saved.len(), Access::Block).unwrap(), disk);
        a.push(Cmd::Undo);
        assert_eq!(bytes(a.tab()), disk);
        assert_eq!(a.tab().buf.doc.revision(), id);
        assert_eq!((a.tab().view.caret, a.tab().view.anchor), (6, 6));
        assert!(!a.tab().buf.doc.dirty());
        a.push(Cmd::Redo);
        assert_eq!(bytes(a.tab()), "甲乙丙丁edited".as_bytes());
        assert_eq!((a.tab().view.caret, a.tab().view.anchor), (12, 12));
        assert!(a.tab().buf.doc.dirty());
        assert_eq!(fs::read(path).unwrap(), disk);
        if save_as {
            assert_eq!(fs::read(original).unwrap(), b"initial");
        }
    }
}

#[test]
fn saving_a_copy_does_not_split_typing_or_mark_a_revision_saved() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = dir.0.join("copy.txt");
    a.push(Cmd::Insert("one".into(), EditKind::Typing));
    a.save(a.id(), Some(path.clone()), true);
    assert!(a.tab().buf.writing());
    a.push(Cmd::Insert("two".into(), EditKind::Typing));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    a.push(Cmd::Insert("three".into(), EditKind::Typing));
    assert_eq!(fs::read(path).unwrap(), b"one");
    assert!(a.modals.is_empty() && a.tab().buf.path.is_none() && a.tab().buf.doc.dirty());
    assert_eq!(bytes(a.tab()), b"onetwothree");
    a.push(Cmd::Undo);
    assert!(bytes(a.tab()).is_empty() && !a.tab().buf.doc.dirty());
    a.push(Cmd::Redo);
    assert_eq!(bytes(a.tab()), b"onetwothree");
}

#[test]
fn undo_during_an_unconfirmed_save_cannot_make_the_document_look_saved() {
    use crate::files::interruption::{fail_at, Point};
    let _one = posted_alone();
    for copy in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let path = named(&mut a, &dir, "original.txt");
        let target = if copy { dir.0.join("copy.txt") } else { path.clone() };
        let b = &mut a.tab_mut().buf;
        let stamp = b.stamp.unwrap();
        let opening = b.opening;
        b.pretend_opening(path.clone(), true);
        fail_at(Point::AfterRename, 64, || {
            a.save(a.id(), copy.then(|| target.clone()), copy);
            assert!(a.tab().buf.writing());
            a.push(Cmd::Undo);
            assert_eq!(bytes(a.tab()), b"initial");
            assert!(!a.tab().buf.doc.dirty());
            assert_eq!(a.tab().buf.needs_backup(), !copy);
            run_posted(&mut a, |a| !a.tab().buf.writing());
        });
        let Ask::Error(msg) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(msg.contains("無法確認是否已存檔"));
        assert_eq!(msg.contains("重新載入已取消"), !copy);
        let b = &a.tab().buf;
        assert!(!b.writing() && b.saving_to().is_none());
        assert_eq!(b.path.as_ref(), Some(&path));
        assert_eq!(b.stamp, Some(stamp));
        assert_eq!(b.doc.dirty(), !copy);
        assert_eq!(b.needs_backup(), !copy);
        assert_eq!(b.confirm_original, !copy);
        assert_eq!(b.wanted().is_some(), copy);
        assert_eq!(b.reloading(), copy);
        assert_eq!(b.opening == opening, copy);
        assert_eq!(fs::read(&target).unwrap(), b"edited");
        a.push(Cmd::Redo);
        assert_eq!(bytes(a.tab()), b"edited");
        assert!(a.tab().buf.doc.dirty());
        a.push(Cmd::Undo);
        assert_eq!(bytes(a.tab()), b"initial");
        assert_eq!(a.tab().buf.doc.dirty(), !copy);
        if copy {
            assert_eq!(fs::read(&path).unwrap(), b"initial");
        } else {
            a.save(a.id(), None, false);
            run_posted(&mut a, |a| !a.tab().buf.writing());
            assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(_))));
            assert_eq!(fs::read(&path).unwrap(), b"edited");
        }
    }
}

#[test]
fn an_unreadable_final_identity_preserves_the_original_and_the_edits() {
    use crate::files::interruption::{fail_at, Point};
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = named(&mut a, &dir, "original.txt");
    let before = a.tab().buf.stamp.unwrap();
    fail_at(Point::Recheck, 5, || {
        a.save(a.id(), None, false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
    });
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.saving_to().is_none());
    assert_eq!(bytes(a.tab()), b"edited");
    assert_eq!(fs::read(&path).unwrap(), b"initial");
    assert_eq!(Stamp::of_path(&path).unwrap(), before);
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
    assert_eq!(fs::read(path).unwrap(), b"edited");
}

#[test]
fn a_cancelled_or_failed_write_releases_the_pending_revision() {
    use crate::files::interruption::{before_reply, fail_at, Point};
    let _one = posted_alone();
    for ask in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let path = named(&mut a, &dir, "original.txt");
        let to = dir.0.join("existing.txt");
        fs::write(&to, b"other").unwrap();
        if ask {
            before_reply(|| a.save(a.id(), Some(to.clone()), false));
        } else {
            fail_at(Point::BeforeRename, 112, || before_reply(|| a.save(a.id(), None, false)));
        }
        a.push(Cmd::Undo);
        assert!(a.tab().buf.needs_backup() && !a.tab().buf.doc.dirty());
        run_posted(&mut a, |a| !a.tab().buf.writing());
        // An offer for a previous revision cannot be accepted after Undo.
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
        assert!(!a.tab().buf.needs_backup() && a.tab().buf.saving_to().is_none());
        assert_eq!(bytes(a.tab()), b"initial");
        assert_eq!(fs::read(path).unwrap(), b"initial");
        assert_eq!(fs::read(to).unwrap(), b"other");
    }
}

#[test]
fn unconfirmed_save_as_binds_neither_a_new_nor_a_named_document() {
    use crate::files::interruption::{fail_at, Point};
    let _one = posted_alone();
    for has_path in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let original = has_path.then(|| named(&mut a, &dir, "original.txt"));
        if !has_path {
            a.push(Cmd::Insert("edited".into(), EditKind::Typing));
        }
        let stamp = a.tab().buf.stamp;
        let target = dir.0.join("new.txt");
        fail_at(Point::AfterRename, 64, || {
            a.save(a.id(), Some(target.clone()), false);
            assert_eq!(a.tab().buf.saving_to(), Some(&target));
            run_posted(&mut a, |a| !a.tab().buf.writing());
        });
        let Ask::Error(msg) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(msg.contains("無法確認是否已存檔"));
        let b = &a.tab().buf;
        assert_eq!(b.path, original);
        assert_eq!(b.stamp, stamp);
        assert!(b.saving_to().is_none() && b.doc.dirty() && b.doc.saved_snapshot().is_none());
        assert_eq!(b.confirm_original, has_path);
        assert_eq!(bytes(a.tab()), b"edited");
        assert_eq!(fs::read(&target).unwrap(), b"edited");
        if let Some(path) = original {
            assert_eq!(fs::read(path).unwrap(), b"initial");
        }
    }
}

#[test]
fn failed_write_keeps_the_dispatched_boundary_but_not_a_clean_mark() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = named(&mut a, &dir, "locked.txt");
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    a.push(Cmd::Insert("a".into(), EditKind::Typing));
    assert!(a.modals.is_empty());
    a.save(a.id(), None, false);
    assert!(a.tab().buf.writing());
    a.push(Cmd::Insert("b".into(), EditKind::Typing));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    drop(lock);
    let error = a.modals.pop_front().unwrap();
    assert_eq!(error.tab, a.id());
    assert!(matches!(error.ask, Ask::Error(message) if !message.is_empty()));
    assert!(a.modals.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"initial");
    assert_eq!(bytes(a.tab()), b"abedited");
    assert!(a.tab().buf.doc.dirty());
    a.push(Cmd::Insert("c".into(), EditKind::Typing));
    assert_eq!(bytes(a.tab()), b"abcedited");
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"aedited");
    assert!(a.tab().buf.doc.dirty());
    a.push(Cmd::Redo);
    assert_eq!(bytes(a.tab()), b"abcedited");
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(fs::read(path).unwrap(), b"initial");
}

#[test]
fn save_all_continues_after_a_blocked_file_and_leaves_only_the_failure_dirty() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "one.txt");
    let second = named(&mut a, &dir, "two.txt");
    let third = named(&mut a, &dir, "three.txt");
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&second).unwrap();
    let focus = a.id();
    a.save_all();
    assert!(a.saves.is_some() && !a.can_save_all());
    assert_eq!(a.tabs.iter().filter(|t| t.buf.writing()).count(), 1);
    run_posted(&mut a, |a| a.saves.is_none());
    drop(lock);
    assert_eq!(a.id(), focus);
    assert_eq!(fs::read(first).unwrap(), b"edited");
    assert_eq!(fs::read(&second).unwrap(), b"initial");
    assert_eq!(fs::read(third).unwrap(), b"edited");
    assert_eq!(a.tabs.iter().map(|t| t.buf.doc.dirty()).collect::<Vec<_>>(), [false, true, false]);
    assert_eq!(bytes(&a.tabs[1]), b"edited");
    assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains("仍需處理 1 份") && s.contains("two.txt"))));
    a.modals.clear();
    a.save_all();
    run_posted(&mut a, |a| a.saves.is_none());
    assert_eq!(fs::read(second).unwrap(), b"edited");
    assert!(!a.can_save_all());
    let watched: Vec<_> = a.tabs.iter().map(|t| (t.id, t.buf.token, t.buf.path.clone().unwrap())).collect();
    assert!(watched.iter().all(|(id, token, path)| watch::registered(*id, *token, path)));
    drop(a);
    assert!(watched.iter().all(|(id, token, path)| !watch::registered(*id, *token, path)));
}

#[test]
fn save_all_continues_after_either_answer_to_an_external_change() {
    let _one = posted_alone();
    for replace in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let first = named(&mut a, &dir, "conflict.txt");
        let tab = a.id();
        let second = named(&mut a, &dir, "next.txt");
        fs::write(&first, b"outside").unwrap();
        a.save_all();
        run_posted(&mut a, |a| !a.modals.is_empty());
        assert!(a.saves.is_some() && a.being_asked(tab));
        assert_eq!(fs::read(&first).unwrap(), b"outside");
        assert_eq!(fs::read(&second).unwrap(), b"initial");
        let question = a.next_question(None).unwrap();
        assert_eq!(question.tab, tab);
        assert!(a.present(tab, &question.ask));
        let Ask::SaveChanged(approval) = question.ask else { panic!("expected a conflict") };
        assert_eq!(approval.path, first);
        a.answer(|a| if replace { a.replace_named_file(tab, *approval) } else { a.stay(tab) });
        run_posted(&mut a, |a| a.saves.is_none() && a.tabs.iter().all(|t| !t.buf.writing()));
        assert_eq!(fs::read(&first).unwrap(), if replace { &b"edited"[..] } else { b"outside" });
        assert_eq!(fs::read(&second).unwrap(), b"edited");
        assert_eq!(bytes(&a.tabs[0]), b"edited");
        assert_eq!(a.tabs[0].buf.doc.dirty(), !replace);
        assert!(!a.tabs[1].buf.doc.dirty());
        if replace {
            assert!(a.modals.is_empty() && !a.can_save_all());
            assert!(a.tab().buf.message.contains("已儲存 2 份，仍需處理 0 份"));
        } else {
            assert!(a.can_save_all());
            assert!(matches!(&a.modals.pop_front().unwrap().ask,
                Ask::Error(s) if s.contains("已儲存 1 份，仍需處理 1 份") && s.contains("conflict.txt")));
            assert!(a.modals.is_empty());
        }
    }
}

#[test]
fn save_all_keeps_the_finished_file_and_reports_both_later_changes() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "finished.txt");
    let second = named(&mut a, &dir, "asking.txt");
    let tab = a.id();
    let third = named(&mut a, &dir, "waiting.txt");
    fs::write(&second, b"outside").unwrap();
    a.save_all();
    run_posted(&mut a, |a| !a.modals.is_empty());
    let m = a.next_question(None).unwrap();
    assert!(m.tab == tab && a.present(tab, &m.ask));
    let Ask::SaveChanged(request) = m.ask else { panic!("missing conflict") };
    assert_eq!(fs::read(&first).unwrap(), b"edited");
    assert!(!a.tabs[0].buf.doc.dirty());
    a.tab_mut().view.queue.push_back(Cmd::Insert("late ".into(), EditKind::Typing));
    a.tabs[2].buf.doc.edit(0, 0, b"new ", 0, EditKind::Single);
    a.answer(|a| a.replace_named_file(tab, *request));
    run_posted(&mut a, |a| a.saves.is_none());
    assert_eq!(fs::read(first).unwrap(), b"edited");
    assert_eq!(fs::read(second).unwrap(), b"outside");
    assert_eq!(fs::read(third).unwrap(), b"initial");
    assert!(a.tabs[1].view.pending_edits());
    a.pump();
    assert_eq!(bytes(&a.tabs[1]), b"late edited");
    assert_eq!(bytes(&a.tabs[2]), b"new edited");
    assert!(a.tabs[1..].iter().all(|t| t.buf.doc.dirty() && !t.buf.writing()));
    let Ask::Error(note) = a.modals.pop_front().unwrap().ask else { panic!("missing summary") };
    assert!(note.contains("已儲存 1 份，仍需處理 2 份"));
    assert!(note.contains("asking.txt") && note.contains("waiting.txt") && !note.contains("finished.txt"));
    assert!(a.modals.is_empty());
    watch::unwatch(a.tabs[0].id);
}

#[test]
fn clearing_during_the_first_save_applies_to_the_rest_of_the_batch() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "one.txt");
    let second = named(&mut a, &dir, "two.txt");
    a.save_all();
    assert!(a.tabs[0].buf.writing() && !a.tabs[1].buf.writing());
    a.forget();
    run_posted(&mut a, |a| a.saves.is_none());
    assert!(a.recent_files.files.is_empty());
    assert_eq!(fs::read(first).unwrap(), b"edited");
    assert_eq!(fs::read(second).unwrap(), b"edited");
    for t in &a.tabs {
        assert!(!t.buf.doc.dirty());
        watch::unwatch(t.id);
    }
}

#[test]
fn save_all_rejects_an_overwrite_answer_if_input_arrives_during_the_question() {
    let _one = posted_alone();
    for composing in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let first = named(&mut a, &dir, "conflict.txt");
        let tab = a.id();
        let second = named(&mut a, &dir, "next.txt");
        fs::write(&first, b"outside").unwrap();
        a.save_all();
        run_posted(&mut a, |a| !a.modals.is_empty());
        let question = a.next_question(None).unwrap();
        assert!(question.tab == tab && a.present(tab, &question.ask));
        let Ask::SaveChanged(approval) = question.ask else { panic!("expected a conflict") };
        assert!(a.save_answer_is_current(tab));
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        } else {
            a.tab_mut().view.queue.push_back(Cmd::Insert("late ".into(), EditKind::Typing));
        }
        assert!(!a.save_answer_is_current(tab));
        a.answer(|a| a.replace_named_file(tab, *approval));
        assert!(!a.tabs[0].buf.writing() && a.tabs[1].buf.writing());
        run_posted(&mut a, |a| a.saves.is_none());
        assert_eq!(fs::read(first).unwrap(), b"outside");
        assert_eq!(fs::read(second).unwrap(), b"edited");
        assert_eq!(bytes(&a.tabs[0]), b"edited");
        assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].view.pending_edits());
        assert!(!a.tabs[1].buf.doc.dirty() && !a.being_asked(tab));
        assert!(matches!(a.modals.pop_front().unwrap().ask,
            Ask::Error(s) if s.contains("已儲存 1 份，仍需處理 1 份") && s.contains("conflict.txt")));
        assert!(a.modals.is_empty());
    }
}

fn overwrite_without_changing_stamp(path: &Path, replacement: &[u8]) {
    let stamp = Stamp::of_path(path).unwrap();
    let time = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, replacement).unwrap();
    fs::OpenOptions::new().write(true).open(path).unwrap().set_modified(time).unwrap();
    assert_eq!(Stamp::of_path(path).unwrap(), stamp);
}

#[test]
fn a_second_save_without_a_digest_never_trusts_timestamps_alone() {
    let _one = posted_alone();
    for local_only in [false, true] {
        for (all, trim) in [(false, false), (true, false), (false, true), (true, true)] {
            let dir = Area::new();
            let mut a = app();
            let path = named(&mut a, &dir, "repeat.txt");
            a.tab_mut().buf.local_only = local_only;
            a.save(a.id(), None, false);
            run_posted(&mut a, |a| !a.tab().buf.writing());
            assert!(!a.tab().buf.doc.dirty() && a.modals.is_empty());
            assert_eq!(a.tab().buf.local_only, local_only);
            assert_eq!(fs::read(&path).unwrap(), b"edited");
            // A saved private copy can lack a digest. Its precise revision can
            // still be available, unless the global undo budget has evicted it.
            a.tab_mut().buf.digest = None;
            a.push(Cmd::Insert("more ".into(), EditKind::Single));
            if trim {
                fastedit_core::document::trim_history(&mut a.tabs, 0, 0, |t| &mut t.buf.doc);
            }
            assert_eq!(a.tab().buf.doc.saved_snapshot().is_none(), trim);
            overwrite_without_changing_stamp(&path, b"theirs");
            if all {
                a.save_all();
            } else {
                a.save(a.id(), None, false);
            }
            run_posted(&mut a, |a| !a.tab().buf.writing());
            let m = a.modals.front().unwrap();
            assert!(m.tab == a.id() && matches!(&m.ask, Ask::SaveChanged(request) if request.path == path));
            assert_eq!(a.saves.is_some(), all);
            assert_eq!(fs::read(&path).unwrap(), b"theirs");
            assert!(a.tab().buf.doc.dirty());
            assert_eq!(bytes(a.tab()), b"more edited");
        }
    }
}

#[test]
fn save_all_skips_an_undo_back_to_the_saved_revision_without_reporting_a_failure() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "one.txt");
    let second = named(&mut a, &dir, "two.txt");
    let last = named(&mut a, &dir, "three.txt");
    a.activate(a.tabs[1].id);
    a.save_all();
    assert!(a.tabs[0].buf.writing());
    a.push(Cmd::Undo);
    assert!(!a.tab().buf.doc.dirty());
    run_posted(&mut a, |a| a.saves.is_none());
    assert_eq!(fs::read(first).unwrap(), b"edited");
    assert_eq!(fs::read(second).unwrap(), b"initial");
    assert_eq!(fs::read(last).unwrap(), b"edited");
    assert!(a.modals.is_empty() && a.tab().buf.message.contains("已儲存 2 份，仍需處理 0 份"));
}

#[test]
fn undo_while_choosing_a_save_as_name_retires_the_question_and_continues() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let tab = a.id();
    a.push(Cmd::Insert("draft".into(), EditKind::Single));
    let next = named(&mut a, &dir, "next.txt");
    a.save_all();
    let m = a.next_question(None).unwrap();
    assert!(m.tab == tab && matches!(m.ask, Ask::SaveAs) && a.present(tab, &m.ask));
    let shown = a.document_question(tab);
    a.push(Cmd::Undo);
    assert!(!a.tab().buf.doc.dirty());
    a.answer(|a| a.answer_document(tab, shown, |_| panic!("stale save accepted")));
    assert!(a.tabs[1].buf.writing());
    run_posted(&mut a, |a| a.saves.is_none());
    assert_eq!(fs::read(next).unwrap(), b"edited");
    assert!(a.tab().buf.path.is_none() && a.modals.is_empty());
    assert!(a.tab().buf.message.contains("已儲存 1 份，仍需處理 0 份"));
}

#[test]
fn save_all_can_pass_a_draft_or_original_check_without_repeating_other_writes() {
    let _one = posted_alone();
    for draft in [true, false] {
        let dir = Area::new();
        let mut a = app();
        let first = named(&mut a, &dir, "one.txt");
        let second = named(&mut a, &dir, "two.txt");
        let last = named(&mut a, &dir, "three.txt");
        let b = &mut a.tabs[0].buf;
        if draft {
            b.parked = Some(Parked::Draft([6; 16]));
            b.begin_restoring();
        } else {
            b.pretend_checking_original();
        }
        a.save_all();
        assert!(a.tabs[1].buf.writing() && !a.tabs[0].buf.writing());
        run_posted(&mut a, |a| a.tabs.iter().all(|t| !t.buf.writing()));
        assert!(a.saves.is_some() && a.modals.is_empty());
        assert_eq!(fs::read(&first).unwrap(), b"initial");
        assert_eq!(fs::read(&second).unwrap(), b"edited");
        assert_eq!(fs::read(&last).unwrap(), b"edited");
        let b = &mut a.tabs[0].buf;
        b.pretend_checked();
        b.end_restoring();
        // Without a matching receipt, the dormant draft must stay unsaved.
        a.continue_saves();
        run_posted(&mut a, |a| a.saves.is_none());
        assert_eq!(a.tabs[0].buf.doc.dirty(), draft);
        if draft {
            rejected(&mut a, "已儲存 2 份，仍需處理 1 份");
            assert_eq!(fs::read(first).unwrap(), b"initial");
        } else {
            assert!(a.tab().buf.message.contains("已儲存 3 份，仍需處理 0 份"));
            assert_eq!(fs::read(first).unwrap(), b"edited");
        }
        assert!(a.modals.is_empty());
    }
}

#[test]
fn waiting_tabs_and_edits_made_after_save_all_are_not_silently_written() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "one.txt");
    let second = named(&mut a, &dir, "two.txt");
    let third = named(&mut a, &dir, "three.txt");
    a.tabs[2].buf.read_only = true;
    a.save_all();
    for t in &mut a.tabs[..2] {
        t.buf.doc.edit(0, 0, b"more ", 0, EditKind::Single);
    }
    run_posted(&mut a, |a| a.saves.is_none());
    assert_eq!(fs::read(first).unwrap(), b"edited");
    assert_eq!(fs::read(second).unwrap(), b"initial");
    assert_eq!(fs::read(third).unwrap(), b"initial");
    assert!(a.tabs.iter().all(|t| t.buf.doc.dirty()));
    assert_eq!(bytes(&a.tabs[0]), b"more edited");
    assert_eq!(bytes(&a.tabs[1]), b"more edited");
    assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains("已儲存 0 份，仍需處理 3 份")
        && ["one.txt", "two.txt", "three.txt"].iter().all(|name| s.contains(name)))));
}

#[test]
fn cancelled_or_stale_names_do_not_lose_untitled_changes_or_block_other_saves() {
    let _one = posted_alone();
    for edit in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let tab = a.id();
        a.push(Cmd::Insert("draft".into(), EditKind::Single));
        let other = named(&mut a, &dir, "named.txt");
        a.save_all();
        let question = a.modals.pop_front().unwrap();
        assert!(matches!(question.ask, Ask::SaveAs) && a.present(tab, &question.ask));
        let stale = dir.0.join("stale.txt");
        if edit {
            a.push(Cmd::Insert("!".into(), EditKind::Single));
            a.answer(|a| a.save(tab, Some(stale.clone()), false));
        } else {
            a.answer(|a| a.stay(tab));
        }
        run_posted(&mut a, |a| a.saves.is_none());
        assert!(!stale.exists());
        assert_eq!(fs::read(other).unwrap(), b"edited");
        assert!(a.tabs[0].buf.doc.dirty() && a.tabs[0].buf.path.is_none());
        assert_eq!(bytes(&a.tabs[0]), if edit { &b"draft!"[..] } else { &b"draft"[..] });
        let draft = a.tabs[0].name();
        assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s)
            if s.contains("已儲存 1 份，仍需處理 1 份") && s.contains(&draft))));
    }
}

#[test]
fn save_copy_never_rebinds_the_original_or_changes_undo_recent_and_dirty_state() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let original = named(&mut a, &dir, "before.txt");
    let copy = dir.0.join("copy.txt");
    let revision = a.tab().buf.doc.revision();
    let stamp = a.tab().buf.stamp;
    a.save(a.id(), Some(copy.clone()), true);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty() && a.recent_files.files.is_empty());
    assert_eq!(fs::read(&copy).unwrap(), b"edited");
    assert_eq!(fs::read(&original).unwrap(), b"initial");
    assert_eq!(a.tab().buf.path.as_ref(), Some(&original));
    assert_eq!(a.tab().buf.stamp, stamp);
    assert_eq!(a.tab().buf.doc.revision(), revision);
    assert!(a.tab().buf.doc.dirty());
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    for (name, why) in [(&copy, "目標已存在"), (&original, "複本不能取代原檔")] {
        a.save(a.id(), Some(name.clone()), true);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        rejected(&mut a, why);
    }
    assert_eq!(fs::read(copy).unwrap(), b"edited");
    assert_eq!(fs::read(original).unwrap(), b"initial");
}

#[test]
fn save_as_only_replaces_the_file_and_revision_that_were_confirmed() {
    let _one = posted_alone();
    for change in ["nothing", "target", "same stamp", "edit", "missing", "opening"] {
        let dir = Area::new();
        let mut a = app();
        let original = named(&mut a, &dir, "from.txt");
        let dest = dir.0.join("to.txt");
        fs::write(&dest, b"theirs").unwrap();
        a.save(a.id(), Some(dest.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
        assert_eq!(fs::read(&dest).unwrap(), b"theirs");
        match change {
            "target" => fs::write(&dest, b"new version").unwrap(),
            "same stamp" => overwrite_without_changing_stamp(&dest, b"latest"),
            "edit" => a.push(Cmd::Insert("new ".into(), EditKind::Single)),
            "missing" => fs::remove_file(&dest).unwrap(),
            "opening" => a.tab_mut().buf.pretend_opening(dest.clone(), false),
            _ => {}
        }
        a.answer(|a| a.replace_named_file(a.id(), *request));
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert_eq!(fs::read(&original).unwrap(), b"initial");
        assert_eq!(a.tab().buf.doc.dirty(), change != "nothing");
        if change == "nothing" {
            assert!(a.modals.is_empty());
            assert_eq!(fs::read(&dest).unwrap(), b"edited");
            assert_eq!(a.tab().buf.path, Some(dest));
        } else {
            rejected(&mut a, match change {
                "edit" => "確認時文件或位置已變更",
                "opening" => "正在開啟",
                _ => "確認後目標已變更",
            });
            assert_eq!(a.tab().buf.path, Some(original));
            match change {
                "edit" => {
                    assert_eq!(bytes(a.tab()), b"new edited");
                    assert_eq!(fs::read(dest).unwrap(), b"theirs");
                }
                "target" => assert_eq!(fs::read(dest).unwrap(), b"new version"),
                "same stamp" => assert_eq!(fs::read(dest).unwrap(), b"latest"),
                "opening" => {
                    assert_eq!(a.tab().buf.wanted(), Some(&dest));
                    assert_eq!(fs::read(dest).unwrap(), b"theirs");
                }
                _ => assert!(!dest.exists()),
            }
        }
    }
}

#[test]
fn permission_to_replace_a_changed_original_is_bound_to_both_revisions() {
    let _one = posted_alone();
    for local in [false, true] {
        for change in ["identical", "create", "reappeared", "edited", "same stamp", "removed", "other file"] {
            let dir = Area::new();
            let mut a = app();
            let path = named(&mut a, &dir, "conflict.txt");
            a.tab_mut().buf.local_only = local;
            let missing = matches!(change, "create" | "reappeared");
            if missing {
                fs::remove_file(&path).unwrap();
            } else {
                fs::write(&path, b"theirs").unwrap();
            }
            a.save(a.id(), None, false);
            run_posted(&mut a, |a| !a.tab().buf.writing());
            let Ask::SaveChanged(request) = a.modals.pop_front().unwrap().ask else { panic!("expected conflict") };
            assert_eq!(request.path, path);
            assert_eq!(request.missing(), missing);
            match change {
                "reappeared" => fs::write(&path, b"new owner").unwrap(),
                "edited" => a.push(Cmd::Insert("more ".into(), EditKind::Single)),
                "same stamp" => overwrite_without_changing_stamp(&path, b"latest"),
                "removed" => fs::remove_file(&path).unwrap(),
                "other file" => {
                    // Only the identity differs. Keep the old file alive to prevent ID reuse.
                    let old = Stamp::of_path(&path).unwrap();
                    let other = dir.0.join("replacement.txt");
                    fs::write(&other, b"theirs").unwrap();
                    fs::File::options().write(true).open(&other).unwrap()
                        .set_modified(fs::metadata(&path).unwrap().modified().unwrap()).unwrap();
                    let new = Stamp::of_path(&other).unwrap();
                    assert!(old.identity_hint(&old) && new.identity_hint(&new) && !old.identity_hint(&new));
                    assert_eq!(new, Stamp { id: new.id, identity: new.identity, ..old });
                    fs::rename(&path, dir.0.join("held.txt")).unwrap();
                    fs::rename(&other, &path).unwrap();
                    assert_eq!(Stamp::of_path(&path).unwrap(), new);
                }
                _ => {}
            }
            let before = fs::read(&path).ok();
            let editor = bytes(a.tab());
            a.answer(|a| a.replace_named_file(a.id(), *request));
            run_posted(&mut a, |a| !a.tab().buf.writing());
            let accepted = matches!(change, "identical" | "create");
            assert_eq!(a.tab().buf.doc.dirty(), !accepted, "{local} {change}");
            assert_eq!(bytes(a.tab()), editor);
            if accepted {
                assert!(a.modals.is_empty());
                assert_eq!(fs::read(&path).unwrap(), b"edited");
            } else {
                rejected(&mut a, match change {
                    "reappeared" => "目標已存在",
                    "edited" => "確認時文件或位置已變更",
                    _ => "確認後目標已變更",
                });
                assert_eq!(fs::read(&path).ok(), before);
            }
        }
    }
}

#[test]
fn a_reload_or_old_discard_during_save_copy_cannot_drop_later_input() {
    use crate::tab::After;
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let original = named(&mut a, &dir, "before.txt");
    let copy = dir.0.join("another.txt");
    a.save(a.id(), Some(copy.clone()), true);
    assert!(a.tab().buf.writing());
    a.leave(a.id(), After::Open(original.clone()));
    a.discard_then(a.id(), After::Open(original.clone()));
    a.push(Cmd::Insert("later ".into(), EditKind::Single));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty());
    assert!(a.tab().buf.after.is_none() && a.tab().buf.wanted().is_none());
    assert_eq!(fs::read(original).unwrap(), b"initial");
    assert_eq!(fs::read(copy).unwrap(), b"edited");
    assert_eq!(bytes(a.tab()), b"later edited");
    assert!(a.tab().buf.doc.dirty());
}

#[test]
fn a_pending_original_check_blocks_file_changes_even_after_save_as() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let original = named(&mut a, &dir, "original.txt");
    let saved = dir.0.join("saved.txt");
    let renamed = dir.0.join("renamed.txt");
    assert!(a.can_manage_file());
    // Hold the original check open as when a restored draft is on screen.
    a.tab_mut().buf.confirm_original = true;
    a.tab_mut().buf.pretend_checking_original();
    for path in [&original, &saved] {
        if path == &saved {
            a.save(a.id(), Some(saved.clone()), false);
            assert!(a.tab().buf.writing());
            run_posted(&mut a, |a| !a.tab().buf.writing());
            assert!(!a.tab().buf.confirm_original && !a.tab().buf.doc.dirty());
            assert_eq!(fs::read(&saved).unwrap(), b"edited");
        }
        assert!(a.tab().buf.checking_original() && !a.can_manage_file());
        for target in [None, Some(renamed.clone())] {
            a.change_file(target);
            let b = &a.tab().buf;
            assert!(!b.writing() && b.saving_to().is_none() && b.file_action().is_none() && !b.locked);
            assert!(b.message.contains("未變更檔案") && a.modals.is_empty());
            assert_eq!(b.path.as_ref(), Some(path));
            assert!(!fs::metadata(path).unwrap().permissions().readonly() && !renamed.exists());
            assert_eq!(bytes(a.tab()), b"edited");
            assert_eq!(fs::read(&original).unwrap(), b"initial");
        }
    }
    a.tab_mut().buf.pretend_checked();
    assert!(a.can_manage_file());
}

#[test]
fn queued_edits_prevent_a_windows_attribute_change_until_they_finish() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = named(&mut a, &dir, "pending.txt");
    for edit in [
        Cmd::Insert("late ".into(), EditKind::Typing), Cmd::Backspace, Cmd::Delete,
        Cmd::Undo, Cmd::Redo, Cmd::Copy { cut: true }, Cmd::Paste(vec![65, 0].into()),
    ] {
        assert!(a.can_manage_file());
        a.tab_mut().view.queue.push_back(edit);
        assert!(a.tab().view.pending_edits() && !a.can_manage_file());
        a.change_file(None);
        assert!(!a.tab().buf.writing() && a.tab().buf.file_action().is_none());
        assert!(a.tab_mut().view.queue.pop_front().is_some());
    }
    // The paste is still a pending edit after conversion has been dispatched.
    let mut units = vec![0; 1 << 20];
    units[0] = b'!' as u16;
    a.push(Cmd::Paste(units.into()));
    assert!(matches!(a.tab().view.queue.front(), Some(Cmd::Pasting(_))));
    a.change_file(None);
    assert!(!a.tab().buf.writing() && !a.can_manage_file());
    run_posted(&mut a, |a| !a.tab().view.pending_edits());
    assert!(a.can_manage_file() && a.modals.is_empty());
    assert_eq!(bytes(a.tab()), b"!edited");
    assert!(!fs::metadata(path).unwrap().permissions().readonly());
}

#[test]
fn switching_the_windows_attribute_rejects_edits_before_they_can_wait_for_a_page() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    named(&mut a, &dir, "attribute.txt");
    a.change_file(None);
    assert!(a.tab().buf.changing_attribute());
    a.tab_mut().view.queue.push_back(Cmd::Select(0, 0));
    for edit in [Cmd::Insert("input".into(), EditKind::Single), Cmd::Undo, Cmd::Redo, Cmd::Paste(vec![65, 0].into())] {
        a.push(edit);
        assert!(!a.tab().view.pending_edits());
        assert!(a.tab().buf.message.contains("暫時不能編輯"));
        assert_eq!(bytes(a.tab()), b"edited");
    }
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.tab().buf.locked && !a.tab().buf.changing_attribute());
    a.pump();
    a.change_file(None);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(!a.tab().buf.locked && !a.tab().buf.changing_attribute());
    a.push(Cmd::Insert("ok".into(), EditKind::Single));
    assert_eq!(bytes(a.tab()), b"okedited");
}

#[test]
fn editor_read_only_blocks_history_cut_and_edit_without_changing_the_attribute() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = named(&mut a, &dir, "a.txt");
    named(&mut a, &dir, "b.txt");
    a.set_read_only(true, true);
    assert!(a.tabs.iter().all(|t| t.buf.read_only && !t.buf.locked));
    a.push(Cmd::SelectAll);
    for c in [Cmd::Undo, Cmd::Delete, Cmd::Copy { cut: true }, Cmd::Insert("text".into(), EditKind::Single)] {
        a.push(c);
        assert_eq!(bytes(a.tab()), b"edited");
    }
    assert!(!fs::metadata(path).unwrap().permissions().readonly());
    a.set_read_only(false, false);
    assert!(a.tabs[0].buf.read_only && !a.tab().buf.read_only);
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    a.tab_mut().buf.locked = true;
    a.set_read_only(true, false);
    a.push(Cmd::Redo);
    assert_eq!(bytes(a.tab()), b"initial");
    assert!(a.tab().buf.locked && !a.tabs[0].buf.read_only);
}

#[test]
fn a_reload_of_the_same_document_does_not_block_its_save() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let path = named(&mut a, &dir, "reload.txt");
    let b = &mut a.tab_mut().buf;
    b.pretend_opening(path.clone(), true);
    b.opening += 1;
    let reload = Version::Opening(b.opening);
    assert!(a.tab().is(reload));
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty());
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.wanted().is_none() && !a.tab().buf.reloading());
    assert!(!a.tab().is(reload));
    a.receive(a.id(), reload, |_, _| panic!("late reload accepted"));
    assert_eq!(bytes(a.tab()), b"edited");
    assert_eq!(fs::read(path).unwrap(), b"edited");
}

#[test]
fn save_as_invalidates_a_reload_but_not_a_separate_unavailable_open() {
    let _one = posted_alone();
    for reload in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let original = named(&mut a, &dir, "original.txt");
        let waiting = if reload { original.clone() } else { dir.0.join("missing").join("pending.txt") };
        let to = dir.0.join("selected.txt");
        let b = &mut a.tab_mut().buf;
        b.pretend_opening(waiting.clone(), reload);
        b.opening += 1;
        let first = crate::tab::Version::Opening(b.opening);
        a.save(a.id(), Some(to.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert_eq!(a.tab().is(first), !reload);
        if reload {
            a.receive(a.id(), first, |_, _| panic!("late reload accepted"));
        }
        let b = &a.tab().buf;
        assert_eq!(b.path.as_ref(), Some(&to));
        assert_eq!(b.wanted(), (!reload).then_some(&waiting));
        assert!(!b.reloading() && !b.doc.dirty() && a.modals.is_empty());
        if !reload {
            a.receive(a.id(), first, move |a, i| {
                let err = io::ErrorKind::NotFound.into();
                a.open_ended(i, Err(err), waiting, 0, (0, 0), crate::opening::Load::Asked { made: true });
            });
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(t) if t.contains("pending.txt")));
            assert!(a.tab().buf.wanted().is_none() && !a.tab().buf.doc.dirty());
            assert_eq!(a.tab().buf.path.as_ref(), Some(&to));
        }
        assert_eq!(bytes(a.tab()), b"edited");
        assert_eq!(fs::read(&original).unwrap(), b"initial");
        assert_eq!(fs::read(&to).unwrap(), b"edited");
    }
}

#[test]
fn a_draft_cannot_replace_its_own_pending_open_by_name_or_alias() {
    let _one = posted_alone();
    for local in [false, true] {
        let dir = Area::new();
        let mut a = app();
        let waiting = dir.0.join("incoming.txt");
        let link = dir.0.join("second.txt");
        let draft = dir.0.join("draft.txt");
        fs::write(&waiting, b"unread").unwrap();
        fs::hard_link(&waiting, &link).unwrap();
        a.tab_mut().buf.pretend_opening(waiting.clone(), false);
        a.tab_mut().buf.destination.local_only = local;
        a.push(Cmd::Insert("mine".into(), EditKind::Typing));
        for named in [false, true] {
            if named {
                a.save(a.id(), Some(draft.clone()), false);
                run_posted(&mut a, |a| !a.tab().buf.writing());
                assert_eq!(fs::read(&draft).unwrap(), b"mine");
                assert!(!a.tab().buf.doc.dirty());
                a.push(Cmd::Insert("!".into(), EditKind::Typing));
            }
            let version = a.tab().buf.doc.snapshot().clone();
            for destination in [&waiting, &link] {
                a.save(a.id(), Some(destination.clone()), false);
                if destination == &waiting {
                    assert!(!a.tab().buf.writing());
                }
                run_posted(&mut a, |a| !a.tab().buf.writing());
                assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(t) if t.contains("正在開啟")));
                let b = &a.tab().buf;
                assert_eq!(b.wanted(), Some(&waiting));
                assert_eq!(b.path.as_ref(), named.then_some(&draft));
                assert!(b.doc.dirty() && b.doc.snapshot().same_as(&version));
                assert_eq!(fs::read(destination).unwrap(), b"unread");
            }
        }
        assert_eq!(fs::read(&draft).unwrap(), b"mine");
        a.save(a.id(), None, false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.wanted(), Some(&waiting));
        assert_eq!(fs::read(&waiting).unwrap(), b"unread");
        assert_eq!(fs::read(&draft).unwrap(), bytes(a.tab()));

        // The pending open still protects its own name, but accepting a
        // replacement must not conflict with the completed first probe.
        let replace = dir.0.join("replace.txt");
        fs::write(&replace, b"theirs").unwrap();
        a.save(a.id(), Some(replace.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.writing());
        let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
        assert!(a.tab().buf.saving_to().is_none());
        assert_eq!(fs::read(&replace).unwrap(), b"theirs");
        a.answer(|a| a.replace_named_file(a.id(), *request));
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
        assert_eq!(a.tab().buf.path.as_ref(), Some(&replace));
        assert_eq!(a.tab().buf.wanted(), Some(&waiting));
        assert_eq!(fs::read(&waiting).unwrap(), b"unread");
        assert_eq!(fs::read(&replace).unwrap(), bytes(a.tab()));
        assert_eq!(fs::read(&draft).unwrap(), bytes(a.tab()));
    }
}

#[test]
fn another_tabs_pending_open_stays_reserved_after_its_draft_gets_a_name() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let draft = named(&mut a, &dir, "draft.txt");
    let owner = a.id();
    let waiting = dir.0.join("waiting.txt");
    let writing = dir.0.join("writing.txt");
    a.tab_mut().buf.pretend_opening(waiting.clone(), false);
    let original = named(&mut a, &dir, "other.txt");
    let other = a.id();
    assert_ne!(owner, other);
    a.tabs[0].buf.pretend_writing(Some(writing.clone()));
    for local in [true, false] {
        let b = &mut a.tabs[0].buf;
        b.local_only = local;
        b.destination.local_only = !local;
        assert_eq!(b.local_only_for(&draft), local);
        assert_eq!(b.local_only_for(&writing), local);
        assert_eq!(b.local_only_for(&waiting), !local);
    }
    for name in [&draft, &waiting, &writing] {
        assert_eq!(a.holder(name.to_str().unwrap()), Some(owner));
        assert!(a.held_elsewhere(other, name));
        assert!(!a.held_elsewhere(owner, name));
    }
    let dest = dir.0.join("WAITING.txt");
    assert!(a.held_elsewhere(other, &dest));
    assert!(!a.held_elsewhere(other, &dir.0.join("waiting.txt.bak")));
    for copy in [false, true] {
        a.save(other, Some(dest.clone()), copy);
        assert!(!a.tab().buf.writing());
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    }
    assert!(a.can_manage_file());
    a.change_file(Some(waiting.clone()));
    assert!(!a.tab().buf.writing());
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert_eq!(a.tabs[0].buf.wanted(), Some(&waiting));
    assert_eq!(a.tab().buf.path.as_ref(), Some(&original));
    assert!(a.tabs.iter().all(|t| t.buf.doc.dirty() && bytes(t) == b"edited"));
    assert!(!waiting.try_exists().unwrap() && !dest.try_exists().unwrap());
    assert_eq!(fs::read(draft).unwrap(), b"initial");
    assert_eq!(fs::read(&original).unwrap(), b"initial");

    // Another tab may have changed the target's identity but not handled
    // the acknowledgement yet. Its write destination is still reserved.
    let alias = dir.0.join("second.txt");
    fs::write(&writing, b"published").unwrap();
    fs::hard_link(&writing, &alias).unwrap();
    a.save(other, Some(alias.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(t) if t.contains("另一個頁籤")));
    assert_eq!(fs::read(&writing).unwrap(), b"published");
    assert_eq!(fs::read(alias).unwrap(), b"published");

    // Releasing one reservation must not release a different pending write.
    a.tabs[0].buf.pretend_arrived();
    assert!(!a.held_elsewhere(other, &waiting) && a.held_elsewhere(other, &writing));
    a.save(other, Some(waiting.clone()), true);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(fs::read(waiting).unwrap(), b"edited");
    assert_eq!(fs::read(original).unwrap(), b"initial");
    assert!(a.modals.is_empty() && a.tab().buf.doc.dirty());
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    a.push(Cmd::Redo);
    assert_eq!(bytes(a.tab()), b"edited");
}

#[test]
fn replacing_a_document_releases_only_its_own_file_action() {
    let _one = posted_alone();
    for action in [Some(Change::Rename("new.txt".into())), Some(Change::ReadOnly(true)), None] {
        let mut t = Tab::new();
        match &action {
            Some(change) => {
                t.buf.begin_file_action(change.clone(), Default::default());
            }
            None => t.buf.pretend_writing(Some("reserved.txt".into())),
        }
        let src = Source::from_bytes(b"new".to_vec(), Enc::Utf8);
        t.reset(Document::new(Snapshot::from_source(src.clone(), Enc::Utf8)), src);
        assert!(t.buf.file_action().is_none());
        assert_eq!(t.buf.writing(), action.is_none());
        assert_eq!(t.buf.saving_to().is_some(), action.is_none());
    }
}

#[derive(Clone, Copy)]
enum StaleBy {
    Content,
    Path,
    Operation,
}

#[test]
fn stale_file_action_replies_do_not_release_the_next_documents_save() {
    use operations::ChangeError::{Rejected, Unconfirmed};
    use StaleBy::*;
    let _one = posted_alone();
    let dir = Area::new();
    for reply in [Change::Rename(dir.0.join("renamed.txt")), Change::ReadOnly(true), Change::ReadOnly(false)] {
        let check = |stale, action: Option<Change>| {
            let finish = |error| stale_reply(&dir, stale, action.clone(), reply.clone(), error);
            finish(None);
            finish(Some(Rejected(io::ErrorKind::PermissionDenied.into())));
            if matches!(reply, Change::ReadOnly(_)) {
                finish(Some(Unconfirmed(io::ErrorKind::NotConnected.into())));
            }
        };
        for stale in [Content, Path] {
            check(stale, None); // A save now owns the reservation.
            check(stale, Some(reply.clone())); // The same action again, under a later number.
        }
        check(Operation, None);
        if matches!(reply, Change::Rename(_)) {
            check(Path, Some(Change::ReadOnly(true)));
        }
    }
}

fn stale_reply(dir: &Area, stale: StaleBy, action: Option<Change>, reply: Change, error: Option<operations::ChangeError>) {
    let mut a = app();
    let from = named(&mut a, dir, "old.txt");
    let token = a.tab().buf.token;
    let old = a.tab().buf.stamp.unwrap();
    let other = dir.0.join("other.txt");
    a.recent_files.add(&from);
    a.recent_files.add(&other);
    let recent = a.recent_files.files.clone();
    a.recent_shown = recent.clone();
    match stale {
        StaleBy::Content => {
            let source = Source::from_bytes(b"new".to_vec(), Enc::Utf8);
            a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
            assert_ne!(a.tab().buf.token, token);
            assert_eq!(a.tab().buf.path.as_ref(), Some(&from));
        }
        StaleBy::Path => a.tab_mut().buf.path = Some(other.clone()),
        StaleBy::Operation => assert!(action.as_ref() != Some(&reply)),
    }
    let path = a.tab().buf.path.clone();
    let reserved = match &action {
        Some(Change::Rename(to)) => Some(to.clone()),
        Some(Change::ReadOnly(_)) => None,
        None => Some(dir.0.join("reserved.txt")),
    };
    let locked = matches!(reply, Change::ReadOnly(false));
    let b = &mut a.tab_mut().buf;
    // The reply belongs to an earlier operation than the one now under way.
    let earlier = b.begin_file_action(reply.clone(), Default::default());
    match &action {
        Some(change) => {
            b.begin_file_action(change.clone(), Default::default());
        }
        None => b.pretend_writing(reserved.clone()),
    }
    b.message = "new work".into();
    b.locked = locked;
    b.stamp = None;
    let renamed = error.is_none() && matches!(reply, Change::Rename(_));
    let unknown = matches!(error, Some(operations::ChangeError::Unconfirmed(_)));
    let result = error.map_or(Ok(old), Err);
    a.receive(a.id(), Version::Any, move |a, i| a.change_finished(i, earlier, from, reply, result));
    let b = &a.tab().buf;
    assert!(b.writing() && !b.confirm_original && b.stamp.is_none());
    assert!(b.file_action() == action.as_ref());
    assert_eq!(b.changing_attribute(), reserved.is_none());
    assert_eq!(b.locked, locked);
    assert_eq!(b.saving_to(), reserved.as_ref());
    assert_eq!(b.path, path);
    assert_eq!(b.message, "new work");
    let notice = a.modals.pop_front().expect("missing notice");
    assert!(notice.tab == a.id() && a.modals.is_empty());
    let Ask::Error(why) = notice.ask else { panic!("expected a notice") };
    assert_eq!(why.contains("唯讀屬性未確認"), unknown);
    if renamed {
        // The rename happened on disk even though the tab moved on.
        assert!(why.contains("old.txt") && why.contains("renamed.txt"));
        assert_eq!(a.recent_files.files, [other]);
        assert!(a.recent_shown.is_empty());
    } else {
        assert_eq!(a.recent_files.files, recent);
        assert_eq!(a.recent_shown, recent);
    }
}

#[test]
fn a_file_actions_own_reply_leaves_the_document_that_replaced_its_own_alone() {
    let _one = posted_alone();
    let dir = Area::new();
    for change in [Change::Rename(dir.0.join("renamed.txt")), Change::ReadOnly(true)] {
        let mut a = app();
        let from = named(&mut a, &dir, "old.txt");
        let stamp = a.tab().buf.stamp.unwrap();
        let op = a.tab_mut().buf.begin_file_action(change.clone(), Default::default());

        let source = Source::from_bytes(b"new".to_vec(), Enc::Utf8);
        a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let (other, reserved) = (dir.0.join("other.txt"), dir.0.join("reserved.txt"));
        let b = &mut a.tab_mut().buf;
        b.path = Some(other.clone());
        b.stamp = None;
        b.pretend_writing(Some(reserved.clone()));
        b.message = "new work".into();

        let rename = matches!(change, Change::Rename(_));
        a.receive(a.id(), Version::Any, move |a, i| a.change_finished(i, op, from, change, Ok(stamp)));
        let b = &a.tab().buf;
        assert_eq!(b.path.as_ref(), Some(&other));
        assert!(b.stamp.is_none() && !b.locked && !b.confirm_original);
        assert_eq!(bytes(a.tab()), b"new");
        assert!(b.writing() && b.file_action().is_none());
        assert_eq!(b.saving_to(), Some(&reserved));
        assert_eq!(b.message, "new work");
        let notice = a.modals.pop_front().expect("missing notice");
        assert!(notice.tab == a.id() && a.modals.is_empty());
        let Ask::Error(why) = notice.ask else { panic!("expected a notice") };
        assert!(why.contains("頁籤在操作期間已更換"));
        assert_eq!(why.contains("old.txt") && why.contains("renamed.txt"), rename);
    }
}

#[test]
fn a_successful_attribute_write_without_confirmation_protects_the_document() {
    let _one = posted_alone();
    for (target, unconfirmed) in [(true, true), (true, false), (false, true), (false, false)] {
        let dir = Area::new();
        let mut a = app();
        let from = named(&mut a, &dir, "attribute.txt");
        a.recent_files.add(&from);
        let change = Change::ReadOnly(target);
        let b = &mut a.tab_mut().buf;
        b.locked = !target;
        let op = b.begin_file_action(change.clone(), Default::default());
        let e = io::Error::other("test");
        let error = if unconfirmed {
            operations::ChangeError::Unconfirmed(e)
        } else {
            operations::ChangeError::Rejected(e)
        };
        a.change_finished(a.active, op, from.clone(), change, Err(error));
        let b = &a.tab().buf;
        assert!(!b.writing() && b.saving_to().is_none() && b.file_action().is_none());
        assert_eq!(b.path.as_ref(), Some(&from));
        assert_eq!(b.locked, unconfirmed || !target);
        assert_eq!(b.confirm_original, unconfirmed);
        assert_eq!(a.can_manage_file(), !unconfirmed);
        assert_eq!(b.message.contains("未確認"), unconfirmed);
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
        if unconfirmed {
            a.push(Cmd::Insert("abc".into(), EditKind::Single));
            assert_eq!(bytes(a.tab()), b"edited");
            assert!(a.tab().buf.doc.dirty());
            a.save(a.id(), None, false);
            assert!(!a.tab().buf.writing() && a.tab().buf.confirm_original);
            rejected(&mut a, "唯讀");
        }
        assert!(a.modals.is_empty());
        assert_eq!(a.recent_files.files, std::slice::from_ref(&from));
        assert_eq!(fs::read(from).unwrap(), b"initial");
    }
}

#[test]
fn failing_to_start_a_file_action_clears_progress_and_releases_its_name() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let source = named(&mut a, &dir, "from.txt");
    let dest = dir.0.join("to.txt");
    for target in [Some(dest.clone()), None] {
        assert!(a.can_manage_file());
        crate::resources::starved(|| a.change_file(target));
        let b = &a.tab().buf;
        assert!(!b.writing() && !b.changing_attribute() && b.saving_to().is_none());
        assert!(b.message.is_empty());
        assert_eq!(b.path.as_ref(), Some(&source));
        assert!(a.can_manage_file() && !b.locked && !dest.exists());
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(s) if s.contains("無法啟動檔案操作")));
    }
}

#[test]
fn renaming_removes_only_the_matching_recent_name() {
    use std::os::windows::ffi::OsStringExt;
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let from = named(&mut a, &dir, "\u{fffd}.txt");
    let to = dir.0.join("new.txt");
    // A non-text name can look identical on screen. Never equate the two.
    let other = dir.0.join(std::ffi::OsString::from_wide(&[0xd800])).with_extension("txt");
    assert_eq!(other.to_string_lossy(), from.to_string_lossy());
    a.recent_files.files = vec![from, other.clone()];
    a.change_file(Some(to.clone()));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty());
    assert_eq!(a.recent_files.files, [to, other]);
}

#[test]
fn rename_and_attribute_commands_retain_dirty_text_history_and_other_files() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let original = named(&mut a, &dir, "one.txt");
    let final_name = dir.0.join("final.txt");
    let taken = dir.0.join("taken.txt");
    fs::write(&taken, "not mine").unwrap();
    a.change_file(Some(taken.clone()));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    rejected(&mut a, "這個名稱已存在");
    assert_eq!(fs::read(taken).unwrap(), b"not mine");
    assert_eq!(a.tab().buf.path.as_ref(), Some(&original));
    a.change_file(Some(final_name.clone()));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(a.tab().buf.path.as_ref(), Some(&final_name));
    assert!(watch::registered(a.id(), a.tab().buf.token, &final_name));
    assert!(!watch::registered(a.id(), a.tab().buf.token, &original));
    assert!(!original.exists());
    assert_eq!(fs::read(&final_name).unwrap(), b"initial");
    assert_eq!(bytes(a.tab()), b"edited");
    assert!(a.tab().buf.doc.dirty());
    for want in [true, false] {
        a.change_file(None);
        // An observation of the new attribute can arrive before the reply.
        assert!(a.tab().buf.changing_attribute());
        a.tab_mut().buf.locked = want;
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert_eq!(a.tab().buf.locked, want);
        assert_eq!(fs::metadata(&final_name).unwrap().permissions().readonly(), want);
        assert_eq!(bytes(a.tab()), b"edited");
    }
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    a.push(Cmd::Redo);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(fs::read(&final_name).unwrap(), b"edited");
    assert!(!original.exists() && !a.tab().buf.doc.dirty());
    assert!(a.tab().buf.local_only);
    assert!(a.modals.is_empty());
}

fn opened_and_edited(a: &mut App, path: &Path) {
    a.open_file(path.to_path_buf());
    run_posted(a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready && a.tab().buf.path.is_some());
    a.push(Cmd::Insert("edit ".into(), EditKind::Typing));
}

#[test]
fn save_all_reads_a_waiting_draft_back_before_saving_it() {
    let _one = posted_alone();
    for damaged in [false, true] {
        let dir = Area::new();
        let (first, second) = (dir.0.join("one.txt"), dir.0.join("two.txt"));
        fs::write(&first, b"first").unwrap();
        fs::write(&second, b"second").unwrap();
        let mut a = app();
        a.begin_session(Some(dir.0.clone()));
        run_posted(&mut a, |a| !a.journal.starting());
        opened_and_edited(&mut a, &first);
        opened_and_edited(&mut a, &second);
        a.quit_asked();
        run_posted(&mut a, |a| a.quit);
        assert!(a.may_quit());
        drop(a);

        let left = crate::files::store::Store::at(dir.0.clone()).unwrap().left_backups().unwrap();
        let (count, drafts) = (left.drafts, left.folder);
        assert!(count > 0);
        let mut a = app();
        a.begin_session(Some(dir.0.clone()));
        let settled = |a: &App| !a.journal.starting() && !a.tab().buf.restoring() && !a.tab().buf.comparing() && !a.tab().buf.checking_original();
        run_posted(&mut a, settled);
        assert!(a.tabs.len() == 2 && a.tabs[0].buf.dormant_draft());
        if damaged {
            let mut broken = 0;
            for entry in fs::read_dir(drafts).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_file() {
                    fs::write(entry.path(), b"broken").unwrap();
                    assert_eq!(fs::read(entry.path()).unwrap(), b"broken");
                    broken += 1;
                }
            }
            // A draft may also have a separate base copy in this directory.
            assert!(broken >= count);
        }
        let focus = a.id();
        assert_ne!(focus, a.tabs[0].id);
        a.save_all();
        assert_eq!(a.id(), focus);
        run_posted(&mut a, |a| {
            assert_eq!(a.id(), focus);
            a.saves.is_none() && a.tabs.iter().all(|t| !t.buf.writing())
        });
        assert_eq!(fs::read(&second).unwrap(), b"edit second");
        assert_eq!(fs::read(&first).unwrap(), if damaged { &b"first"[..] } else { b"edit first" });
        let told = a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains("仍需處理 1 份")));
        assert_eq!(told, damaged);
        if !damaged {
            assert!(a.modals.is_empty());
        }
    }
}

#[test]
fn save_all_waits_for_the_original_of_a_restored_draft_to_be_read_back() {
    let _one = posted_alone();
    // Also submit Save All after the upgrade check to verify its idle notice.
    for (changed, upgraded, waiting) in [
        (false, false, true), (true, false, true), (false, true, true), (true, true, true), (false, true, false),
    ] {
        let dir = Area::new();
        let path = dir.0.join("one.txt");
        fs::write(&path, b"first").unwrap();
        let mut a = app();
        a.begin_session(Some(dir.0.clone()));
        run_posted(&mut a, |a| !a.journal.starting());
        opened_and_edited(&mut a, &path);
        a.quit_asked();
        run_posted(&mut a, |a| a.quit);
        assert!(a.may_quit() && a.tab().buf.protected());
        drop(a);
        if changed {
            fs::write(&path, b"outside").unwrap();
        }

        let mut a = app();
        a.begin_session(Some(dir.0.clone()));
        // run_posted dispatches one job at a time. Stop after reading the
        // draft, before dispatching the worker's answer about its original.
        run_posted(&mut a, |a| !a.journal.starting() && a.tab().buf.checking_original());
        assert_eq!(bytes(a.tab()), b"edit first");
        assert!(a.tab().buf.doc.dirty());
        if waiting {
            a.save_all();
            assert!(a.saves.is_some() && !a.tab().buf.writing() && a.modals.is_empty());
        }
        if upgraded {
            let tab = a.id();
            let b = &mut a.tab_mut().buf;
            assert!(!b.stamp.unwrap().encrypted);
            b.observed_encryption(tab, b.token, Some(&path), b.stamp);
        }
        run_posted(&mut a, |a| !a.tab().buf.checking_original());
        let b = &a.tab().buf;
        assert!(watch::registered(a.id(), b.token, &path));
        if upgraded {
            assert!(b.stamp.unwrap().encrypted && b.confirm_original);
        }
        if !waiting {
            assert!(!b.message.contains("正在核對") && b.message.contains("確認"));
            assert_eq!(bytes(a.tab()), b"edit first");
            assert_eq!(fs::read(&path).unwrap(), b"first");
            a.save_all();
        }
        assert!(a.tab().buf.writing() && a.saves.is_some());
        let confirm = changed || upgraded;
        let original = if changed { &b"outside"[..] } else { b"first" };
        if confirm {
            run_posted(&mut a, |a| !a.modals.is_empty());
            let question = a.next_question(None).unwrap();
            assert_eq!(question.tab, a.id());
            assert!(matches!(&question.ask, Ask::SaveChanged(p) if p.path == path));
            assert_eq!(fs::read(&path).unwrap(), original);
            assert!(a.present(question.tab, &question.ask));
            a.answer(|a| a.stay(question.tab));
        }
        run_posted(&mut a, |a| a.saves.is_none() && !a.tab().buf.writing());
        assert_eq!(a.tab().buf.doc.dirty(), confirm);
        assert_eq!(bytes(a.tab()), b"edit first");
        assert_eq!(fs::read(&path).unwrap(), if confirm { original } else { b"edit first" });
        if confirm {
            rejected(&mut a, "已儲存 0 份，仍需處理 1 份");
        }
        assert!(a.modals.is_empty());
    }
}

#[test]
fn closing_during_save_all_drops_the_batch_and_asks_again() {
    let _one = posted_alone();
    for whole in [true, false] {
        let dir = Area::new();
        let mut a = app();
        let first = named(&mut a, &dir, "one.txt");
        let second = named(&mut a, &dir, "two.txt");
        a.save_all();
        assert!(a.saves.is_some() && a.tabs[0].buf.writing());
        let waiting = a.tabs[1].id;
        if whole {
            a.quit_asked();
        } else {
            a.close_tab(waiting);
        }
        assert!(a.saves.is_none());
        run_posted(&mut a, |a| a.tabs.iter().all(|t| !t.buf.writing()) && !a.modals.is_empty());
        assert!(a.saves.is_none() && !a.quit);
        let m = a.next_question(None).unwrap();
        assert_eq!(m.tab, waiting);
        assert!(matches!(m.ask, Ask::Dirty(crate::tab::After::Close)) && a.present(m.tab, &m.ask));
        assert_eq!(a.id(), waiting);
        a.answer(|a| a.stay(waiting));
        assert!(a.modals.is_empty() && a.round.is_none() && !a.quit);
        assert!(!a.tabs[0].buf.doc.dirty() && a.tabs[1].buf.doc.dirty());
        assert_eq!(fs::read(&first).unwrap(), b"edited");
        assert_eq!(fs::read(&second).unwrap(), b"initial");
    }
}

#[test]
fn closing_the_tab_being_saved_waits_for_a_second_request_without_asking_again() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let first = named(&mut a, &dir, "one.txt");
    let saving = a.id();
    let second = named(&mut a, &dir, "two.txt");
    let waiting = a.id();
    let third = named(&mut a, &dir, "three.txt");
    a.activate(saving);
    a.save_all();
    assert!(a.tab().buf.writing());
    a.close_tab(saving);
    assert!(a.saves.is_some() && a.round.is_none() && a.modals.is_empty());
    assert!(a.tab().buf.message.contains("存完後請再關一次"));
    assert_eq!(a.id(), saving);
    run_posted(&mut a, |a| !a.tabs[0].buf.writing());
    assert!(!a.tabs[0].buf.doc.dirty() && a.tabs[1].buf.writing());
    assert_eq!(fs::read(first).unwrap(), b"edited");
    a.close_tab(saving);
    assert!(a.at(saving).is_none() && a.saves.is_some() && a.round.is_none());
    assert_eq!(a.id(), waiting);
    run_posted(&mut a, |a| a.saves.is_none() && a.tabs.iter().all(|t| !t.buf.writing()));
    assert!(a.modals.is_empty() && !a.quit && a.tabs.iter().all(|t| !t.buf.doc.dirty()));
    assert_eq!(fs::read(second).unwrap(), b"edited");
    assert_eq!(fs::read(third).unwrap(), b"edited");
    assert!(a.tab().buf.message.contains("已儲存 3 份，仍需處理 0 份"));
}

const PAGE_BYTES: usize = fastedit_core::source::PAGE;

fn numbered_page(i: u64) -> Vec<u8> {
    let mut block = b"abcdefg\n".repeat(PAGE_BYTES / 8);
    block[..8].copy_from_slice(format!("{i:07}\n").as_bytes());
    block
}

fn saved_in_order(mut input: impl std::io::Read, count: u64) -> std::io::Result<bool> {
    let mut page = vec![0; PAGE_BYTES];
    input.read_exact(&mut page[..5])?;
    if &page[..5] != b"edit " {
        return Ok(false);
    }
    for i in 0..count {
        input.read_exact(&mut page)?;
        if page != numbered_page(i) {
            return Ok(false);
        }
    }
    Ok(input.read(&mut page[..1])? == 0)
}

#[test]
fn large_save_check_detects_reordered_truncated_and_extra_bytes() {
    let mut bytes = b"edit ".to_vec();
    bytes.extend(numbered_page(1));
    bytes.extend(numbered_page(0));
    assert!(!saved_in_order(&bytes[..], 2).unwrap());
    bytes[5..].rotate_left(PAGE_BYTES);
    assert!(saved_in_order(&bytes[..], 2).unwrap());
    assert!(saved_in_order(&bytes[..bytes.len() - 1], 2).is_err());
    bytes.push(0);
    assert!(!saved_in_order(&bytes[..], 2).unwrap());
}

#[test]
fn a_large_file_read_on_demand_goes_on_working_after_a_rename() {
    use std::io::Write;
    let _one = posted_alone();
    let dir = Area::new();
    let (old, new) = (dir.0.join("large.txt"), dir.0.join("renamed.txt"));
    // Too large to be held in memory, so pages are read from the file as needed.
    let blocks = (fastedit_core::SMALL_FILE + (2 << 20)) / PAGE_BYTES as u64;
    let mut file = fs::File::create(&old).unwrap();
    for i in 0..blocks {
        file.write_all(&numbered_page(i)).unwrap();
    }
    drop(file);
    let len = blocks * PAGE_BYTES as u64;
    let mut a = app();
    a.open_file(old.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.can_manage_file());
    assert!(!a.tab().buf.source.in_memory());
    a.change_file(Some(new.clone()));
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert_eq!(a.tab().buf.path.as_ref(), Some(&new));
    // A page from the middle, which the cache does not keep after counting lines.
    let middle = (blocks / 2) * PAGE_BYTES as u64;
    let page = a.tab().buf.doc.snapshot().read(middle, middle + 8, Access::Block).unwrap();
    assert_eq!(page, &numbered_page(blocks / 2)[..8]);
    a.push(Cmd::Insert("edit ".into(), EditKind::Typing));
    // The first change to such a file asks for a local copy, and waits for it.
    assert!(matches!(a.modals.pop_front().map(|m| m.ask), Some(Ask::Copy)));
    a.make_copy(a.id());
    run_posted(&mut a, |a| a.tab().buf.state != State::Copying);
    crate::window::pump_queued(&mut a);
    assert!(a.tab().buf.state == State::Ready && a.tab().buf.doc.dirty());
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
    assert!(a.modals.is_empty() && !a.tab().buf.doc.dirty());
    assert!(!old.exists());
    assert_eq!(fs::metadata(&new).unwrap().len(), len + 5);
    assert!(saved_in_order(fs::File::open(&new).unwrap(), blocks).unwrap());
}
