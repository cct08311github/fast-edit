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
    let Modal { tab, ask } = a.modals.pop_front().expect("a question");
    assert!(matches!(ask, Ask::Dirty(After::Close)) && a.modals.is_empty());
    assert!(a.present(tab, &ask));
    assert_eq!(a.id(), tab);
    tab
}
fn text(a: &App, tab: u64) -> Vec<u8> {
    let s = a.tabs[a.at(tab).unwrap()].buf.doc.snapshot();
    s.read(0, s.len(), UI).unwrap()
}
const STAMP: Stamp = Stamp { len: 0, modified: 0, id: (0, 0), encrypted: false };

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
    a.tabs[2].buf.saving = true;
    a.quit_asked();
    assert!(!a.quit && a.modals.is_empty());
    a.save_ended(2, Err(SaveError::Io("full".into())), "x.txt".into(), false, revision, token);
    assert!(!a.quit && a.round.is_none());
    assert!(matches!(a.modals.pop_front(), Some(Modal { ask: Ask::Error(_), .. })));
    assert_eq!(text(&a, ids[2]), b"text 2");

    a.tabs[2].buf.saving = true;
    a.quit_asked();
    a.save_ended(2, Ok(STAMP), "x.txt".into(), false, revision, token);
    assert!(a.quit && a.modals.is_empty());
}

#[test]
fn a_tab_being_saved_is_not_closed() {
    let (mut a, ids) = five(&[]);
    a.tabs[0].buf.saving = true;
    a.close(Which::One);
    assert!(a.round.is_none() && open_ids(&a) == ids);
    assert!(!a.tabs[0].buf.message.is_empty());
    a.close(Which::All);
    assert_eq!(open_ids(&a), [ids[0]]);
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
fn a_question_that_no_longer_stands_is_not_put() {
    let (mut a, ids) = five(&[1]);
    a.quit_asked();
    let m = a.modals.pop_front().unwrap();
    a.call_off();
    assert!(!a.present(m.tab, &m.ask));
    assert_eq!(a.id(), ids[0]);
}
