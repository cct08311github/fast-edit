//! Closing tabs and leaving: what is asked, what closes, and that nothing is lost.
use super::*;
use crate::app::Modal;
use crate::files::{SaveError, Stamp};
use crate::view::UI;
use fastedit_core::EditKind;
use windows::Win32::Foundation::HWND;

/// Tabs A to E; typing has gone into those named in `dirty`. The first is on screen.
fn five(dirty: &[usize]) -> (App, Vec<u64>) {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for _ in 1..5 {
        a.add_tab();
    }
    for &i in dirty {
        a.tabs[i].buf.doc.edit(0, 0, format!("text {i}").as_bytes(), 0, EditKind::Single);
    }
    let ids: Vec<u64> = a.tabs.iter().map(|t| t.id).collect();
    a.activate(ids[0]);
    (a, ids)
}
fn open_ids(a: &App) -> Vec<u64> {
    a.tabs.iter().map(|t| t.id).collect()
}
/// The one question waiting, as the window takes it: after showing its tab.
fn put(a: &mut App) -> u64 {
    let Modal { tab, ask, .. } = a.modals.pop_front().expect("a question");
    assert!(matches!(ask, Ask::Dirty(After::Close)) && a.modals.is_empty());
    assert!(a.present(tab, &ask));
    assert_eq!(a.id(), tab);
    tab
}
fn text(a: &App, tab: u64) -> Vec<u8> {
    let s = a.tabs[a.at(tab).unwrap()].buf.doc.snapshot();
    s.read(0, s.len(), UI).unwrap()
}
const STAMP: Stamp = Stamp { len: 0, modified: 0, id: (0, 0), identity: None, encrypted: false };

#[test]
fn composition_survives_a_close_and_blocks_logoff_until_the_result_arrives() {
    let (mut a, ids) = five(&[]);
    a.tab_mut().view.comp = Some((vec![0x3105], 1));
    assert!(a.unsaved() && a.tab().view.pending_edits());
    assert!(a.tab().view.queue.is_empty());
    a.close_tab(ids[0]);
    a.close_tab(ids[1]);
    a.close(Which::All);
    a.quit_asked();
    assert_eq!(open_ids(&a), ids);
    assert!(a.round.is_none() && !a.quit && !a.may_quit());
    assert_eq!(a.tab().view.comp, Some((vec![0x3105], 1)));
    a.tab_mut().view.comp = None;
    a.push(crate::edit::Cmd::Insert("八".into(), EditKind::Single));
    assert_eq!(text(&a, ids[0]), "八".as_bytes());
    a.close_tab(ids[0]);
    assert_eq!(put(&mut a), ids[0]);
}

#[test]
fn a_sign_out_without_backups_explains_pending_input_even_in_a_clean_document() {
    use crate::edit::Cmd;
    for composing in [false, true] {
        let (mut a, ids) = five(&[]);
        assert!(!a.backup_enabled() && !a.unsaved());
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        } else {
            a.tabs[2].view.queue.push_back(Cmd::Insert("late".into(), EditKind::Typing));
        }
        assert!(a.unsaved() && a.tabs.iter().all(|t| !t.buf.doc.dirty()));
        a.session_ending();
        assert_eq!(open_ids(&a), ids);
        assert!(!a.quit && a.round.is_none() && a.modals.is_empty());
        assert!(a.tab().buf.message.contains("輸入尚未完成"));
        assert!(!a.finish_sign_out(std::time::Duration::from_secs(1)));
        if composing {
            assert_eq!(a.tab_mut().view.comp.take(), Some((vec![0x3105], 1)));
        } else {
            assert_eq!(a.tabs[2].view.queue.len(), 1);
            a.activate(ids[2]);
            a.pump();
            assert_eq!(text(&a, ids[2]), b"late");
        }
    }
}

#[test]
fn composition_starting_after_the_close_round_still_prevents_window_destruction() {
    let (mut a, ids) = five(&[]);
    a.quit_asked();
    assert!(a.quit);
    a.tab_mut().view.comp = Some((vec![0x3105], 1));
    assert!(!a.may_quit());
    assert!(!a.quit && a.unsaved() && a.leaving.is_none());
    a.ask(ids[1], Ask::SaveAs);
    assert!(a.next_question(None).is_err());
    assert_eq!(a.id(), ids[0]);
    a.tab_mut().view.comp = None;
    assert_eq!(a.next_question(None).ok().unwrap().tab, ids[1]);
}

#[test]
fn closing_or_saving_cannot_skip_edits_waiting_for_a_scan() {
    use crate::edit::Cmd;
    use crate::tab::State;
    let (mut a, ids) = five(&[]);
    a.tabs[0].buf.state = State::Loading;
    for _ in 0..65 {
        a.push(Cmd::Insert("x".into(), EditKind::Typing));
    }
    assert!(a.unsaved());
    a.save(ids[0], Some("pending.txt".into()), false);
    assert!(!a.tabs[0].buf.writing());
    a.activate(ids[1]);
    a.close(Which::All);
    assert_eq!(open_ids(&a), ids);
    a.quit_asked();
    assert!(!a.may_quit());
    a.tabs[0].buf.state = State::Ready;
    a.activate(ids[0]);
    a.pump();
    assert_eq!(text(&a, ids[0]), vec![b'x'; 65]);
    a.close_tab(ids[0]);
    assert_eq!(put(&mut a), ids[0]);
}

#[test]
fn asking_to_make_a_copy_keeps_the_original_keystroke() {
    use crate::edit::Cmd;
    use crate::tab::State;
    let (mut a, _) = five(&[]);
    a.tabs[0].buf.state = State::ReadOnly;
    a.push(Cmd::Insert("abc".into(), EditKind::Single));
    a.pump();
    assert_eq!(a.modals.len(), 1);
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Copy));
    assert!(a.unsaved());
    a.tabs[0].buf.state = State::Ready;
    a.pump();
    assert_eq!(text(&a, a.id()), b"abc");
}

#[test]
fn leaving_asks_about_every_unsaved_tab_and_shows_it() {
    let (mut a, ids) = five(&[1, 3]);
    a.quit_asked();
    assert_eq!(put(&mut a), ids[1]);
    a.discard_then(ids[1], After::Close);
    assert!(!a.quit);
    assert_eq!(put(&mut a), ids[3]);
    a.discard_then(ids[3], After::Close);
    assert!(a.quit && a.modals.is_empty());
    // Nothing is closed on the way out.
    assert_eq!(open_ids(&a), ids);
}

#[test]
fn cancelling_leaves_every_tab_and_no_trace_of_leaving() {
    let (mut a, ids) = five(&[1, 3]);
    a.quit_asked();
    let first = put(&mut a);
    a.discard_then(first, After::Close);
    let second = put(&mut a);
    a.stay(second);
    assert!(!a.quit && a.round.is_none() && a.modals.is_empty());
    assert_eq!((open_ids(&a), text(&a, ids[1]), text(&a, ids[3])), (ids.clone(), b"text 1".to_vec(), b"text 3".to_vec()));
    // A save finishing later does not bring the leaving back.
    a.advance();
    assert!(!a.quit && a.modals.is_empty());
    // Asked again, the earlier "no" does not count.
    a.quit_asked();
    assert_eq!(put(&mut a), ids[1]);
}

#[test]
fn leaving_waits_for_saves_and_stops_if_one_fails() {
    let (mut a, ids) = five(&[2]);
    let (revision, token) = (a.tabs[2].buf.doc.revision(), a.tabs[2].buf.token);
    a.tabs[2].buf.pretend_writing(None);
    a.quit_asked();
    assert!(!a.quit && a.modals.is_empty());
    a.save_ended(2, Err(SaveError::Io(std::io::Error::other("full"))), "x.txt".into(), false, revision, token);
    assert!(!a.quit && a.round.is_none());
    assert!(matches!(a.modals.pop_front(), Some(Modal { ask: Ask::Error(_), .. })));
    assert_eq!(text(&a, ids[2]), b"text 2");

    a.tabs[2].buf.pretend_writing(None);
    a.quit_asked();
    a.save_ended(2, Ok(STAMP.into()), "x.txt".into(), false, revision, token);
    assert!(a.quit && a.modals.is_empty());
}

#[test]
fn a_tab_being_saved_is_not_closed() {
    let (mut a, ids) = five(&[]);
    a.tabs[0].buf.pretend_writing(None);
    a.close(Which::One);
    assert!(a.round.is_none() && open_ids(&a) == ids);
    assert!(!a.tabs[0].buf.message.is_empty());
    a.close(Which::All);
    assert_eq!(open_ids(&a), [ids[0]]);
}

#[test]
fn closing_all_leaves_the_explanation_on_a_surviving_tab() {
    let (mut a, ids) = five(&[]);
    a.tabs[1].buf.pretend_writing(None);
    a.close(Which::All);
    assert_eq!(open_ids(&a), [ids[1]]);
    assert_eq!(a.id(), ids[1]);
    assert!(a.tab().buf.message.contains("正在存檔的頁籤沒有關閉"));
}

#[test]
fn closing_one_shows_the_one_to_its_right_else_to_its_left() {
    let (mut a, ids) = five(&[]);
    a.activate(ids[2]);
    a.close(Which::One);
    assert_eq!(a.id(), ids[3]);
    a.activate(ids[4]);
    a.close(Which::One);
    assert_eq!(a.id(), ids[3]);
    // One behind: the screen does not move.
    a.close_tab(ids[0]);
    assert_eq!((a.id(), open_ids(&a)), (ids[3], vec![ids[1], ids[3]]));
}

#[test]
fn closing_the_last_leaves_an_empty_one() {
    let (mut a, ids) = five(&[]);
    a.close(Which::All);
    assert_eq!(a.tabs.len(), 1);
    assert!(!ids.contains(&a.id()) && a.tab().buf.is_blank() && a.modals.is_empty());
}

#[test]
fn closing_many_asks_one_at_a_time_then_returns() {
    let (mut a, ids) = five(&[0, 2, 4]);
    a.activate(ids[1]);
    a.close(Which::Others);
    assert_eq!(put(&mut a), ids[0]);
    a.discard_then(ids[0], After::Close);
    // Nothing has gone yet.
    assert_eq!(a.tabs.len(), 5);
    assert_eq!(put(&mut a), ids[2]);
    a.discard_then(ids[2], After::Close);
    assert_eq!(put(&mut a), ids[4]);
    a.discard_then(ids[4], After::Close);
    assert_eq!((open_ids(&a), a.id()), (vec![ids[1]], ids[1]));
}

#[test]
fn left_right_and_unchanged() {
    let (mut a, ids) = five(&[0, 4]);
    a.activate(ids[2]);
    a.close(Which::Left);
    let first = put(&mut a);
    a.stay(first);
    assert_eq!(open_ids(&a), ids);
    a.activate(ids[2]);
    a.close(Which::Unchanged);
    assert_eq!(open_ids(&a), [ids[0], ids[4]]);
    a.activate(ids[0]);
    a.close(Which::Right);
    let last = put(&mut a);
    a.discard_then(last, After::Close);
    assert_eq!((open_ids(&a), a.id()), (vec![ids[0]], ids[0]));
}

#[test]
fn content_that_changed_after_the_answer_is_asked_about_again() {
    let (mut a, ids) = five(&[1, 2]);
    a.quit_asked();
    put(&mut a);
    a.discard_then(ids[1], After::Close);
    a.tabs[1].buf.doc.edit(0, 0, b"late ", 0, EditKind::Single);
    put(&mut a);
    a.discard_then(ids[2], After::Close);
    assert!(!a.quit);
    assert_eq!(put(&mut a), ids[1]);
}

#[test]
fn a_dirty_answer_cannot_discard_or_save_input_arriving_in_the_dialog() {
    for close in [false, true] {
        for queued in [false, true] {
            for save in [false, true] {
                let (mut a, ids) = five(&[1]);
                let tab = ids[1];
                if close {
                    a.close_tab(tab);
                } else {
                    a.leave(tab, After::Open("reload.txt".into()));
                }
                let m = a.next_question(None).unwrap();
                assert!(a.present(tab, &m.ask));
                let Ask::Dirty(after) = m.ask else { panic!("expected dirty question") };
                let shown = a.document_question(tab);
                if queued {
                    a.tab_mut().view.queue.push_back(crate::edit::Cmd::Insert("late ".into(), EditKind::Typing));
                } else {
                    a.tab_mut().buf.doc.edit(0, 0, b"late ", 0, EditKind::Single);
                }
                a.answer(|a| a.answer_document(tab, shown, |a| {
                    if save { a.save_then(tab, after) } else { a.discard_then(tab, after) }
                }));
                assert_eq!(open_ids(&a), ids);
                assert!(a.round.is_none() && !a.quit && a.modals.is_empty());
                assert!(a.tab().buf.wanted().is_none() && a.tab().buf.after.is_none() && !a.tab().buf.writing());
                assert_eq!(a.tab().view.pending_edits(), queued);
                a.pump();
                assert_eq!(text(&a, tab), b"late text 1");
            }
        }
    }
}

#[test]
fn save_as_after_choosing_save_on_close_does_not_take_later_input() {
    use crate::edit::Cmd;
    let _one = crate::window::posted_alone();
    for composing in [true, false] {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("later.txt");
        let (mut a, ids) = five(&[1]);
        let tab = ids[1];
        a.close_tab(tab);
        let m = a.next_question(None).unwrap();
        assert!(a.present(tab, &m.ask));
        let Ask::Dirty(after @ After::Close) = m.ask else { panic!("expected close") };
        let shown = a.document_question(tab);
        a.answer(|a| a.answer_document(tab, shown, |a| a.save_then(tab, after)));
        let m = a.next_question(None).unwrap();
        assert!(matches!(m.ask, Ask::SaveAs) && a.present(tab, &m.ask));
        let shown = a.document_question(tab);
        if composing {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        } else {
            a.push(Cmd::Insert("late ".into(), EditKind::Typing));
        }
        a.answer(|a| a.answer_document(tab, shown, |a| a.save(tab, Some(path.clone()), false)));
        assert_eq!(open_ids(&a), ids);
        assert!(a.round.is_none() && !a.quit && a.modals.is_empty());
        assert!(a.tab().buf.path.is_none() && a.tab().buf.after.is_none() && !a.tab().buf.writing());
        assert!(!path.try_exists().unwrap());
        if composing {
            assert_eq!(a.tab().view.comp, Some((vec![0x3105], 1)));
            assert_eq!(text(&a, tab), b"text 1");
        } else {
            assert_eq!(text(&a, tab), b"late text 1");
        }
        assert!(a.tab().buf.doc.dirty());
    }
}

#[test]
fn a_save_as_dialog_cannot_name_a_changed_document() {
    for replaced in [false, true] {
        let (mut a, ids) = five(&[0]);
        let tab = ids[0];
        a.ask(tab, Ask::SaveAs);
        let m = a.next_question(None).unwrap();
        assert!(a.present(tab, &m.ask));
        let shown = a.document_question(tab);
        if replaced {
            a.new_file(tab);
            a.tab_mut().buf.doc.edit(0, 0, b"replacement", 0, EditKind::Single);
        } else {
            a.tab_mut().buf.path = Some("moved.txt".into());
        }
        a.answer(|a| a.answer_document(tab, shown, |_| panic!("stale name accepted")));
        assert!(a.tab().buf.doc.dirty() && !a.tab().buf.writing());
        assert_eq!(text(&a, tab), if replaced { &b"replacement"[..] } else { b"text 0" });
    }
}

#[test]
fn a_question_that_no_longer_stands_is_not_put() {
    let (mut a, ids) = five(&[1]);
    a.quit_asked();
    let m = a.modals.pop_front().unwrap();
    a.call_off();
    assert!(!a.present(m.tab, &m.ask));
    assert_eq!(a.id(), ids[0]);
}

#[test]
fn save_all_skips_a_question_if_input_is_waiting_before_it_is_shown() {
    use crate::edit::Cmd;
    let (mut a, ids) = five(&[1, 2]);
    a.save_all();
    let m = a.next_question(None).unwrap();
    assert!(m.tab == ids[1] && matches!(m.ask, Ask::SaveAs));
    assert!(a.save_answer_is_current(m.tab));
    let version = a.tabs[1].buf.doc.revision();
    a.tabs[1].view.queue.push_back(Cmd::Insert("late ".into(), EditKind::Typing));
    assert!(!a.save_answer_is_current(m.tab));
    assert!(!a.present(m.tab, &m.ask));
    assert_eq!(a.id(), ids[0]);
    // The window acknowledges a skipped question with an empty answer.
    a.answer(|_| {});
    assert!(!a.being_asked(ids[1]) && !a.tabs[1].buf.writing());
    assert_eq!(a.tabs[1].buf.doc.revision(), version);
    assert!(a.tabs[1].view.pending_edits());
    let next = a.next_question(None).unwrap();
    assert!(next.tab == ids[2] && matches!(next.ask, Ask::SaveAs));
    assert!(a.present(next.tab, &next.ask));
    a.answer(|a| a.stay(next.tab));
    assert!(a.saves.is_none() && !a.being_asked(ids[2]));
    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(s) if s.contains("已儲存 0 份，仍需處理 2 份")));
    assert!(a.modals.is_empty());
    a.activate(ids[1]);
    assert_eq!(text(&a, ids[1]), b"late text 1");
    assert!(a.tabs[1].buf.doc.dirty() && !a.tabs[1].view.pending_edits());
}

#[test]
fn a_question_being_shown_or_answered_is_not_asked_again() {
    let (mut a, ids) = five(&[1]);
    a.quit_asked();
    let m = a.next_question(None).expect("a question");
    let shown = a.document_question(m.tab);
    // A background result arrives while the dialog is open.
    a.advance();
    a.receive(ids[0], crate::tab::Version::Any, |_, _| {});
    assert!(a.modals.is_empty());
    a.answer(|a| a.answer_document(m.tab, shown, |a| a.save_then(m.tab, After::Close)));
    // "Save as" is now what is waiting for the person, and then what is open.
    a.advance();
    assert!(a.modals.len() == 1 && matches!(a.modals[0].ask, Ask::SaveAs));
    assert!(a.next_question(None).is_ok());
    a.advance();
    assert!(a.modals.is_empty() && !a.quit);
    a.answer(|a| a.stay(m.tab));
    assert!(a.round.is_none());
}

#[test]
fn the_warning_is_on_the_actual_survivor_even_with_two_saves() {
    let (mut a, ids) = five(&[]);
    a.activate(ids[2]);
    a.tabs[0].buf.pretend_writing(None);
    a.tabs[4].buf.pretend_writing(None);
    a.close(Which::All);
    assert_eq!(open_ids(&a), [ids[0], ids[4]]);
    assert_eq!(a.id(), ids[4]);
    assert!(a.tab().buf.message.contains("正在存檔"));
    assert!(!a.tabs[0].buf.message.contains("正在存檔"));
}

#[test]
fn automatic_exit_cannot_discard_changes_or_cut_short_a_save() {
    let (mut a, ids) = five(&[]);
    a.quit = true;
    a.carry_on();
    assert!(!a.quit && !a.may_quit());
    a.quit = true;
    a.tabs[2].buf.pretend_writing(None);
    assert!(!a.may_quit() && !a.quit);
    a.tabs[2].buf.pretend_idle();
    a.quit = true;
    a.tabs[3].buf.doc.edit(0, 0, b"late", 0, EditKind::Single);
    assert!(!a.may_quit() && !a.quit);
    assert_eq!(text(&a, ids[3]), b"late");
    a.quit_asked();
    assert_eq!(put(&mut a), ids[3]);
    a.discard_then(ids[3], After::Close);
    assert!(a.may_quit());
}

#[test]
fn what_comes_after_the_decision_to_quit_can_still_stop_it() {
    let (mut a, ids) = five(&[]);
    a.quit_asked();
    assert!(a.quit && a.may_quit());
    // A question put since then.
    a.ask(ids[2], Ask::SaveAs);
    assert!(!a.may_quit() && !a.quit && !a.tab().buf.message.is_empty());
    a.modals.clear();
    // Its answer started a save.
    a.quit_asked();
    a.tabs[2].buf.pretend_writing(None);
    assert!(!a.may_quit() && !a.quit);
    a.tabs[2].buf.pretend_idle();
    // Or left something unsaved.
    a.quit_asked();
    a.tabs[2].buf.doc.edit(0, 0, b"late", 0, EditKind::Single);
    assert!(!a.may_quit() && !a.quit);
    // It can still be closed: ask again, and answer.
    a.quit_asked();
    assert_eq!(put(&mut a), ids[2]);
    a.discard_then(ids[2], After::Close);
    // A notice alone does not hold it up.
    a.ask(ids[0], Ask::Error("x".into()));
    assert!(a.may_quit());
}

#[test]
fn going_on_working_calls_off_a_quit_that_waits_for_a_save() {
    let (mut a, _) = five(&[2]);
    let (revision, token) = (a.tabs[2].buf.doc.revision(), a.tabs[2].buf.token);
    a.tabs[2].buf.pretend_writing(None);
    a.quit_asked();
    assert!(a.closing_after_save() && a.modals.is_empty());
    a.carry_on();
    assert!(!a.closing_after_save() && a.round.is_none());
    a.save_ended(2, Ok(STAMP.into()), "x.txt".into(), false, revision, token);
    assert!(!a.quit && !a.may_quit());
}

#[test]
fn the_end_of_the_session_leaves_the_questions_to_be_found() {
    let (mut a, ids) = five(&[]);
    a.tabs[2].buf.pretend_writing(None);
    a.session_ending();
    assert!(a.round.is_none() && !a.quit);
    a.tabs[2].buf.pretend_idle();
    a.tabs[2].buf.doc.edit(0, 0, b"mine", 0, EditKind::Single);
    a.session_ending();
    assert!(a.modals.len() == 1 && a.modals[0].background && a.modals[0].tab == ids[2]);
}

#[test]
fn the_next_quit_question_after_a_save_reply_waits_for_a_pause() {
    let (mut a, ids) = five(&[1, 3]);
    let b = &mut a.tabs[1].buf;
    let (revision, token) = (b.doc.revision(), b.token);
    b.pretend_writing(None);
    a.quit_asked();
    assert!(!a.quit && a.modals.is_empty());
    a.receive(ids[1], crate::tab::Version::Any, move |a, i| {
        a.save_ended(i, Ok(STAMP.into()), "first.txt".into(), false, revision, token);
    });
    assert!(matches!(a.next_question(Some(std::time::Duration::ZERO)), Err(Some(_))));
    let m = a.next_question(Some(std::time::Duration::from_secs(1))).expect("after pause");
    assert!(m.background && matches!(m.ask, Ask::Dirty(After::Close)));
    assert_eq!(m.tab, ids[3]);
    a.answer(|a| a.stay(m.tab));
    assert!(!a.quit && a.round.is_none());
    assert_eq!(text(&a, ids[3]), b"text 3");
}

#[test]
fn a_question_from_the_background_waits_for_a_pause_in_typing() {
    let (mut a, ids) = five(&[1]);
    let tab = ids[1];
    a.receive(tab, crate::tab::Version::Any, move |a, _| a.ask(tab, Ask::Error("full".into())));
    assert!(a.modals[0].background);
    let just = Some(std::time::Duration::ZERO);
    assert!(matches!(a.next_question(just), Err(Some(_))));
    // One asked for by hand goes ahead of it.
    a.close_tab(ids[1]);
    let m = a.next_question(just).ok().expect("at once");
    assert!(matches!(m.ask, Ask::Dirty(_)) && !m.background);
    a.answer(|a| a.stay(m.tab));
    assert!(a.modals.len() == 1 && a.modals[0].background && matches!(a.modals[0].ask, Ask::Error(_)));
    a.tab_mut().view.comp = Some((vec![0x3105], 1));
    assert!(a.next_question(None).is_err());
    a.tab_mut().view.comp = None;
    let m = a.next_question(Some(std::time::Duration::from_secs(1))).ok().expect("after a pause");
    assert!(matches!(m.ask, Ask::Error(_)));
    assert!(matches!(a.next_question(None), Err(None)));
}

#[test]
fn a_menu_acts_on_the_tab_it_was_opened_over() {
    let (mut a, ids) = five(&[]);
    a.activate(ids[3]);
    assert!(a.aim(Some(ids[1])) && a.id() == ids[1]);
    a.close_tab(ids[2]);
    assert!(!a.aim(Some(ids[2])) && a.id() == ids[1]);
    assert!(a.aim(None) && a.id() == ids[1]);
}

#[test]
fn a_round_goes_on_when_an_answer_fails_on_the_spot() {
    let (mut a, ids) = five(&[1]);
    let tab = ids[1];
    let path = std::path::PathBuf::from("a.txt");
    // Reloading asks about the changes; closing the same tab then waits behind that.
    a.leave(tab, After::Open(path.clone()));
    a.close_tab(tab);
    let m = a.next_question(None).ok().expect("the question about reloading");
    assert!(a.modals.is_empty());
    // "No": drop and reload, which cannot even be started.
    crate::background::FAIL.set(true);
    a.answer(|a| a.discard_then(m.tab, After::Open(path)));
    crate::background::FAIL.set(false);
    let asked: Vec<bool> = a.modals.iter().map(|m| matches!(m.ask, Ask::Dirty(After::Close))).collect();
    assert_eq!(asked, [false, true], "the failure, then the question of the round");
}

#[test]
fn batch_closing_leaves_pinned_tabs_and_close_still_asks_about_one() {
    let (mut a, ids) = five(&[0]);
    a.toggle_pin(ids[0]);
    a.toggle_pin(ids[1]);
    a.close(Which::All);
    assert_eq!(open_ids(&a), [ids[0], ids[1]]);
    assert!(a.modals.is_empty());
    a.close(Which::Unpinned);
    assert!(a.round.is_none() && open_ids(&a) == [ids[0], ids[1]]);
    a.activate(ids[0]);
    a.close(Which::One);
    assert_eq!(put(&mut a), ids[0]);
    a.stay(ids[0]);
    assert_eq!((open_ids(&a), text(&a, ids[0])), (vec![ids[0], ids[1]], b"text 0".to_vec()));
}

#[test]
fn the_pin_lets_go_and_the_middle_button_passes_a_pinned_tab_by() {
    let (mut a, ids) = five(&[]);
    a.toggle_pin(ids[2]);
    a.middle_close(ids[2]);
    assert_eq!(a.tabs.len(), 5);
    a.press_close(ids[2]);
    assert!(a.tabs.len() == 5 && a.pinned() == 0);
    a.press_close(ids[2]);
    a.middle_close(ids[3]);
    assert_eq!(open_ids(&a), [ids[0], ids[1], ids[4]]);
}

#[test]
fn a_refused_save_as_says_why_and_what_to_do() {
    use crate::files::SaveError;
    let refused = |why: SaveError| {
        let (mut a, ids) = five(&[0]);
        let i = a.at(ids[0]).unwrap();
        let token = a.tabs[i].buf.token;
        a.save_ended(i, Err(why), "new.txt".into(), false, 0, token);
        match a.modals.pop_back().map(|m| m.ask) {
            Some(Ask::Error(t)) => t,
            _ => panic!("no message"),
        }
    };
    let (cannot, silent) = (refused(SaveError::MaybeElsewhere), refused(SaveError::NoAnswer));
    assert!(cannot.contains("無法判斷") && cannot.contains("關閉那個頁籤"), "{cannot}");
    assert!(silent.contains("沒有回應") && silent.contains("連線"), "{silent}");
    assert_ne!(cannot, silent);
}

#[test]
fn a_batch_close_of_only_pinned_tabs_says_why_nothing_happened() {
    let (mut a, ids) = five(&[]);
    a.close(Which::Left);
    assert!(a.tab().buf.message.is_empty(), "nothing was chosen at all");
    for &t in &ids {
        a.toggle_pin(t);
    }
    a.close(Which::Others);
    assert_eq!(a.tabs.len(), 5);
    assert!(a.tab().buf.message.contains("釘選"), "{}", a.tab().buf.message);
}

#[test]
fn a_failed_restore_stops_closing_and_leaves_one_retry_for_the_draft() {
    use crate::session::tests::Area;
    use crate::window::{posted_alone, run_posted};

    let _one = posted_alone();
    for switch_back in [false, true] {
        let d = Area::new();
        let start = || {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.begin_session(Some(d.0.clone()));
            run_posted(&mut a, |a| !a.journal.starting() && !a.tab().buf.restoring());
            assert!(a.backup_enabled());
            a
        };
        let mut a = start();
        a.tab_mut().buf.doc.edit(0, 0, b"first draft", 0, EditKind::Single);
        a.new_tab();
        a.tab_mut().buf.doc.edit(0, 0, b"next draft", 0, EditKind::Single);
        a.checkpoint(true);
        run_posted(&mut a, |a| a.tabs.iter().all(|t| t.buf.protected()));
        drop(a);

        let mut a = start();
        let ids = open_ids(&a);
        assert_eq!((ids.len(), a.active), (2, 1));
        assert!(a.tabs[0].buf.dormant_draft());
        // Switching tabs starts the first restore. On a second close the
        // failed tab is already on screen, so the close itself starts it.
        for expected in [1, 2] {
            crate::resources::starved(|| a.close_tab(ids[0]));
            assert_eq!(a.id(), ids[0]);
            let b = &a.tab().buf;
            assert_eq!(b.opening, expected);
            assert!(b.dormant_draft() && !b.restoring() && b.unrestorable.is_some());
            assert!(a.round.is_none() && !a.quit);
            assert_eq!(open_ids(&a), ids);
            assert_eq!(a.modals.len(), 1);
            let m = a.modals.pop_front().unwrap();
            assert_eq!(m.tab, ids[0]);
            assert!(matches!(m.ask, Ask::Unrestorable { disabling: false, .. }));
        }

        if switch_back {
            a.activate(ids[1]);
        }
        a.close_tab(ids[0]);
        assert!(a.round.is_some() && a.tab().buf.restoring() && a.modals.is_empty());
        assert_eq!(a.tab().buf.opening, 3);
        a.advance();
        assert_eq!(a.tab().buf.opening, 3);
        run_posted(&mut a, |a| !a.tab().buf.restoring());
        assert_eq!(put(&mut a), ids[0]);
        assert_eq!(text(&a, ids[0]), b"first draft");
        assert_eq!(text(&a, ids[1]), b"next draft");
        a.stay(ids[0]);
        assert_eq!(open_ids(&a), ids);
    }
}
