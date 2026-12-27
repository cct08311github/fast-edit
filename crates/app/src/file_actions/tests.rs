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
        assert!(a.tab().buf.saving);
        // No window dispatches the reply before run_posted. The test
        // controls the order even when the actual write is very fast.
        insert(&mut a, "丙");
        run_posted(&mut a, |a| !a.tab().buf.saving);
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
        watch::unwatch(a.id());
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
    assert!(a.tab().buf.saving);
    a.push(Cmd::Insert("two".into(), EditKind::Typing));
    run_posted(&mut a, |a| !a.tab().buf.saving);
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
        b.wanted = Some(path.clone());
        b.reloading = true;
        fail_at(Point::AfterRename, 64, || {
            a.save(a.id(), copy.then(|| target.clone()), copy);
            assert!(a.tab().buf.saving);
            a.push(Cmd::Undo);
            assert_eq!(bytes(a.tab()), b"initial");
            assert!(!a.tab().buf.doc.dirty());
            run_posted(&mut a, |a| !a.tab().buf.saving);
        });
        let Ask::Error(msg) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(msg.contains("無法確認是否已存檔"));
        assert_eq!(msg.contains("重新載入已取消"), !copy);
        let b = &a.tab().buf;
        assert!(!b.saving && b.saving_to.is_none());
        assert_eq!(b.path.as_ref(), Some(&path));
        assert_eq!(b.stamp, Some(stamp));
        assert_eq!(b.doc.dirty(), !copy);
        assert_eq!(b.confirm_original, !copy);
        assert_eq!(b.wanted.is_some(), copy);
        assert_eq!(b.reloading, copy);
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
            run_posted(&mut a, |a| !a.tab().buf.saving);
            assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(_))));
            assert_eq!(fs::read(&path).unwrap(), b"edited");
        }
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
            assert_eq!(a.tab().buf.saving_to.as_ref(), Some(&target));
            run_posted(&mut a, |a| !a.tab().buf.saving);
        });
        let Ask::Error(msg) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(msg.contains("無法確認是否已存檔"));
        let b = &a.tab().buf;
        assert_eq!(b.path, original);
        assert_eq!(b.stamp, stamp);
        assert!(b.saving_to.is_none() && b.doc.dirty() && b.doc.saved_snapshot().is_none());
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
    assert!(a.tab().buf.saving);
    a.push(Cmd::Insert("b".into(), EditKind::Typing));
    run_posted(&mut a, |a| !a.tab().buf.saving);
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
    assert_eq!(a.tabs.iter().filter(|t| t.buf.saving).count(), 1);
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
    for (all, trim) in [(false, false), (true, false), (false, true), (true, true)] {
        let dir = Area::new();
        let mut a = app();
        let path = named(&mut a, &dir, "repeat.txt");
        a.tab_mut().buf.local_only = all;
        a.save(a.id(), None, false);
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert!(!a.tab().buf.doc.dirty());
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
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(_))));
        assert_eq!(fs::read(&path).unwrap(), b"theirs");
        assert!(a.tab().buf.doc.dirty());
        assert_eq!(bytes(a.tab()), b"more edited");
        watch::unwatch(a.id());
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
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(a.modals.is_empty() && a.recent_files.files.is_empty());
    assert_eq!(fs::read(&copy).unwrap(), b"edited");
    assert_eq!(fs::read(&original).unwrap(), b"initial");
    assert_eq!(a.tab().buf.path.as_ref(), Some(&original));
    assert_eq!(a.tab().buf.stamp, stamp);
    assert_eq!(a.tab().buf.doc.revision(), revision);
    assert!(a.tab().buf.doc.dirty());
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    for name in [&copy, &original] {
        a.save(a.id(), Some(name.clone()), true);
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    }
    assert_eq!(fs::read(copy).unwrap(), b"edited");
    assert_eq!(fs::read(original).unwrap(), b"initial");
}

#[test]
fn save_as_only_replaces_the_file_and_revision_that_were_confirmed() {
    let _one = posted_alone();
    for change in ["nothing", "target", "same stamp", "edit", "missing"] {
        let dir = Area::new();
        let mut a = app();
        let original = named(&mut a, &dir, "from.txt");
        let dest = dir.0.join("to.txt");
        fs::write(&dest, b"theirs").unwrap();
        a.save(a.id(), Some(dest.clone()), false);
        run_posted(&mut a, |a| !a.tab().buf.saving);
        let Ask::Replace(request) = a.modals.pop_front().unwrap().ask else { panic!("expected confirmation") };
        assert_eq!(fs::read(&dest).unwrap(), b"theirs");
        match change {
            "target" => fs::write(&dest, b"new version").unwrap(),
            "same stamp" => overwrite_without_changing_stamp(&dest, b"latest"),
            "edit" => a.push(Cmd::Insert("new ".into(), EditKind::Single)),
            "missing" => fs::remove_file(&dest).unwrap(),
            _ => {}
        }
        a.answer(|a| a.replace_named_file(a.id(), *request));
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert_eq!(fs::read(&original).unwrap(), b"initial");
        assert_eq!(a.tab().buf.doc.dirty(), change != "nothing");
        if change == "nothing" {
            assert!(a.modals.is_empty());
            assert_eq!(fs::read(&dest).unwrap(), b"edited");
            assert_eq!(a.tab().buf.path, Some(dest));
        } else {
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
            assert_eq!(a.tab().buf.path, Some(original));
            match change {
                "edit" => {
                    assert_eq!(bytes(a.tab()), b"new edited");
                    assert_eq!(fs::read(dest).unwrap(), b"theirs");
                }
                "target" => assert_eq!(fs::read(dest).unwrap(), b"new version"),
                "same stamp" => assert_eq!(fs::read(dest).unwrap(), b"latest"),
                _ => assert!(!dest.exists()),
            }
        }
        watch::unwatch(a.id());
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
            run_posted(&mut a, |a| !a.tab().buf.saving);
            let Ask::SaveChanged(request) = a.modals.pop_front().unwrap().ask else { panic!("expected conflict") };
            assert_eq!(request.path, path);
            assert_eq!(request.missing(), missing);
            match change {
                "reappeared" => fs::write(&path, b"new owner").unwrap(),
                "edited" => a.push(Cmd::Insert("more ".into(), EditKind::Single)),
                "same stamp" => overwrite_without_changing_stamp(&path, b"latest"),
                "removed" => fs::remove_file(&path).unwrap(),
                "other file" => {
                    fs::remove_file(&path).unwrap();
                    fs::write(&path, b"other").unwrap();
                }
                _ => {}
            }
            let before = fs::read(&path).ok();
            let editor = bytes(a.tab());
            a.answer(|a| a.replace_named_file(a.id(), *request));
            run_posted(&mut a, |a| !a.tab().buf.saving);
            let accepted = matches!(change, "identical" | "create");
            assert_eq!(a.tab().buf.doc.dirty(), !accepted, "{local} {change}");
            assert_eq!(bytes(a.tab()), editor);
            if accepted {
                assert!(a.modals.is_empty());
                assert_eq!(fs::read(&path).unwrap(), b"edited");
            } else {
                assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
                assert_eq!(fs::read(&path).ok(), before);
            }
            watch::unwatch(a.id());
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
    assert!(a.tab().buf.saving);
    a.leave(a.id(), After::Open(original.clone()));
    a.discard_then(a.id(), After::Open(original.clone()));
    a.push(Cmd::Insert("later ".into(), EditKind::Single));
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(a.modals.is_empty());
    assert!(a.tab().buf.after.is_none() && a.tab().buf.wanted.is_none());
    assert_eq!(fs::read(original).unwrap(), b"initial");
    assert_eq!(fs::read(copy).unwrap(), b"edited");
    assert_eq!(bytes(a.tab()), b"later edited");
    assert!(a.tab().buf.doc.dirty());
}

#[test]
fn switching_the_windows_attribute_rejects_edits_before_they_can_wait_for_a_page() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    named(&mut a, &dir, "attribute.txt");
    a.change_file(None);
    assert!(a.tab().buf.changing_attribute);
    a.tab_mut().view.queue.push_back(Cmd::Select(0, 0));
    a.push(Cmd::Insert("input".into(), EditKind::Single));
    assert!(!a.tab().view.pending_edits());
    assert!(a.tab().buf.message.contains("暫時不能編輯"));
    assert_eq!(bytes(a.tab()), b"edited");
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(a.tab().buf.locked && !a.tab().buf.changing_attribute);
    a.pump();
    a.change_file(None);
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(!a.tab().buf.locked && !a.tab().buf.changing_attribute);
    a.push(Cmd::Insert("ok".into(), EditKind::Single));
    assert_eq!(bytes(a.tab()), b"okedited");
    watch::unwatch(a.id());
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
fn rename_and_attribute_commands_retain_dirty_text_history_and_other_files() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = app();
    let original = named(&mut a, &dir, "one.txt");
    let final_name = dir.0.join("final.txt");
    let taken = dir.0.join("taken.txt");
    fs::write(&taken, "not mine").unwrap();
    a.change_file(Some(taken.clone()));
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    assert_eq!(fs::read(taken).unwrap(), b"not mine");
    assert_eq!(a.tab().buf.path.as_ref(), Some(&original));
    a.change_file(Some(final_name.clone()));
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&final_name));
    assert!(!original.exists());
    assert_eq!(fs::read(&final_name).unwrap(), b"initial");
    assert_eq!(bytes(a.tab()), b"edited");
    assert!(a.tab().buf.doc.dirty());
    for want in [true, false] {
        a.change_file(None);
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert_eq!(a.tab().buf.locked, want);
        assert_eq!(fs::metadata(&final_name).unwrap().permissions().readonly(), want);
        assert_eq!(bytes(a.tab()), b"edited");
    }
    a.push(Cmd::Undo);
    assert_eq!(bytes(a.tab()), b"initial");
    a.push(Cmd::Redo);
    a.save(a.id(), None, false);
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert_eq!(fs::read(&final_name).unwrap(), b"edited");
    assert!(!original.exists() && !a.tab().buf.doc.dirty());
    assert!(a.tab().buf.local_only);
    assert!(a.modals.is_empty());
    watch::unwatch(a.id());
}
