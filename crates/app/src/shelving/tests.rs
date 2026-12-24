use crate::app::{App, Ask};
use crate::files::SaveError;
use crate::tab::{After, State};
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
    let dir = std::env::temp_dir().join(format!("fastedit-reopen-{}", std::process::id()));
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
    let saved = crate::files::save(a.tab().buf.doc.snapshot(), &file, a.tab().buf.stamp, false, false);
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
