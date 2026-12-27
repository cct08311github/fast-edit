//! When there are no threads to be had, and when a great many files are asked for.
use crate::app::{App, Ask, Modal};
use crate::background::FAIL;
use crate::tab::{After, State};
use fastedit_core::EditKind;
use std::path::PathBuf;
use windows::Win32::Foundation::HWND;

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}
fn typed() -> App {
    let mut a = app();
    a.tabs[0].buf.doc.edit(0, 0, b"mine", 0, EditKind::Single);
    a
}
fn error(a: &mut App) -> String {
    match a.modals.pop_front() {
        Some(Modal { ask: Ask::Error(t), .. }) => t,
        _ => panic!("an explanation"),
    }
}
/// Runs `f` as on a system that can start no thread.
fn starved(f: impl FnOnce()) {
    FAIL.set(true);
    f();
    FAIL.set(false);
}

#[test]
fn a_save_that_cannot_start_keeps_the_content_and_ends_the_round() {
    let mut a = typed();
    let tab = a.id();
    a.quit_asked();
    a.modals.clear();
    starved(|| a.save_then_to(tab, "never-written.txt".into()));
    let buf = &a.tabs[0].buf;
    assert!(!buf.saving && buf.saving_to.is_none() && buf.after.is_none() && buf.doc.dirty());
    assert!(a.round.is_none() && !a.quit);
    assert!(error(&mut a).contains("仍在編輯器中"));
    assert!(!std::path::Path::new("never-written.txt").exists());
}

#[test]
fn failing_to_dispatch_a_save_does_not_break_typing() {
    use crate::edit::Cmd;
    let dir = crate::session::tests::Area::new();
    let path = dir.0.join("unwritten.txt");
    let mut a = app();
    a.push(Cmd::Insert("abc".into(), EditKind::Typing));
    starved(|| a.save(a.id(), Some(path.clone()), false));
    assert!(!a.tab().buf.saving && !path.exists());
    assert!(error(&mut a).contains("仍在編輯器中"));
    a.push(Cmd::Insert("def".into(), EditKind::Typing));
    assert_eq!(a.tab().buf.doc.snapshot().len(), 6);
    a.push(Cmd::Undo);
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().is_empty());
    a.push(Cmd::Redo);
    assert!(a.tab().buf.doc.dirty());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 6, crate::view::UI).unwrap(), b"abcdef");
}

#[test]
fn a_file_that_cannot_start_opening_leaves_no_tab() {
    let mut a = typed();
    let first = a.id();
    starved(|| a.open_file("a.txt".into()));
    assert_eq!((a.tabs.len(), a.id()), (1, first));
    assert!(error(&mut a).contains("系統資源不足"));
}

#[test]
fn a_failed_open_does_not_reserve_the_spelling_in_the_batch() {
    for mut a in [app(), typed()] {
        let first = a.id();
        starved(|| a.open_now(vec!["once.txt".into(), "ONCE.TXT".into()]));
        assert_eq!((a.tabs.len(), a.id()), (1, first));
        let message = error(&mut a);
        assert!(message.contains("once.txt") && message.contains("ONCE.TXT"));
    }
}

#[test]
fn a_copy_that_cannot_start_leaves_the_file_as_it_was() {
    let mut a = app();
    a.tabs[0].buf.state = State::ReadOnly;
    let tab = a.id();
    starved(|| a.make_copy(tab));
    assert!(a.tabs[0].buf.state == State::ReadOnly);
    error(&mut a);
}

#[test]
fn a_great_many_files_are_asked_about_first() {
    let files = |n: usize| (0..n).map(|i| PathBuf::from(format!("many-{i}.txt"))).collect::<Vec<_>>();
    let mut a = app();
    a.open_files(files(101));
    let Some(Modal { tab, ask, .. }) = a.modals.pop_front() else { panic!("a question") };
    assert!(matches!(&ask, Ask::ManyFiles(f) if f.len() == 101) && a.present(tab, &ask));
    // Nothing has happened, so "no" needs nothing.
    assert!(a.tabs.len() == 1 && a.tab().buf.is_blank());
    a.open_now(files(101));
    assert_eq!(a.tabs.len(), 101);
    let mut b = app();
    b.open_files(files(100));
    assert!(b.modals.is_empty() && b.tabs.len() == 100);
}

#[test]
fn saving_onto_a_file_another_tab_has_is_refused_before_anything_is_written() {
    let mut a = typed();
    let mine = a.id();
    let other = a.add_tab();
    // Loaded in one, still on its way in another, and in another spelling.
    for (loading, asked) in [(false, "Taken.TXT"), (true, "taken.txt")] {
        let i = a.at(other).unwrap();
        let held = std::path::absolute("taken.txt").unwrap();
        (a.tabs[i].buf.path, a.tabs[i].buf.wanted) = if loading { (None, Some(held)) } else { (Some(held), None) };
        a.quit_asked();
        a.modals.clear();
        a.save_then_to(mine, std::path::absolute(asked).unwrap());
        let buf = &a.tabs[0].buf;
        assert!(!buf.saving && buf.path.is_none() && buf.doc.dirty() && buf.after.is_none());
        assert!(a.round.is_none() && error(&mut a).contains("另一個頁籤"));
    }
}

impl App {
    /// As the dialogs do it: save under this name, then go on with the round.
    fn save_then_to(&mut self, tab: u64, to: PathBuf) {
        let i = self.at(tab).unwrap();
        self.tabs[i].buf.after = Some(After::Close);
        self.save(tab, Some(to), false);
    }
}
