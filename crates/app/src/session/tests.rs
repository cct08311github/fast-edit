use super::*;
use crate::edit::Cmd;
use crate::files;
use crate::watch;
use crate::window::{posted_alone, run_posted};
use fastedit_core::tabs::Mark;
use fastedit_core::{Access, EditKind};
use std::fs;
use std::time::Duration;
use windows::Win32::Foundation::HWND;

mod backup;
pub(crate) use backup::encrypt_fixture;

/// Where tests put their files: in the project, never the system's temporary folder.
pub(crate) fn test_root() -> PathBuf {
    let d = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("target");
    fs::create_dir_all(&d).unwrap();
    d
}

pub(crate) struct Area(pub(crate) PathBuf);
impl Area {
    pub(crate) fn new() -> Area {
        let base = test_root().join(format!("fe-session-{}", files::unique()));
        fs::create_dir(&base).unwrap();
        Area(base)
    }
    pub(crate) fn entry(&self, n: usize) -> Entry {
        let path = self.0.join(format!("tab-{n}.txt"));
        fs::write(&path, "\u{feff}中文\r\nabc").unwrap();
        Entry {
            path: Some(spelling(&path).unwrap()),
            stamp: Some(Stamp::of_path(&path).unwrap().into()),
            enc: Some(Enc::Utf8),
            crlf: true,
            caret: 9,
            anchor: 6,
            mark: Mark { pinned: n == 0, color: (n % 5) as u8 },
            ..Default::default()
        }
    }
    pub(crate) fn seed(&self, record: &Session) {
        let mut store = Store::at(self.0.clone()).unwrap();
        store.load();
        store.write_session(record).unwrap();
        store.write_settings(&Settings { recent: false, single_row: true, font_size: 19, ..Default::default() }).unwrap();
    }
}
impl Drop for Area {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Shortens the wait for the session lock until dropped, also by a failing test.
struct ShortLockWait(Duration);

impl ShortLockWait {
    fn new() -> Self {
        Self(TEST_LOCK_WAIT.replace(Duration::from_millis(100)))
    }
}

impl Drop for ShortLockWait {
    fn drop(&mut self) {
        TEST_LOCK_WAIT.set(self.0);
    }
}

#[test]
fn a_shortened_lock_wait_is_put_back_when_a_test_fails() {
    // The delay is thread-local and copied before the worker starts.
    // This test neither starts a worker nor touches the posted queue.
    let before = TEST_LOCK_WAIT.get();
    let failed = std::panic::catch_unwind(|| {
        let _wait = ShortLockWait::new();
        panic!("a failing test");
    });
    assert!(failed.is_err() && TEST_LOCK_WAIT.get() == before);
}

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}

#[test]
fn restore_reads_only_the_selected_file_and_rechecks_before_exit() {
    let _one = posted_alone();
    let d = Area::new();
    let mut s = Session { tabs: vec![d.entry(0), d.entry(1), d.entry(2)], active: 1, ..Session::default() };
    let gone = s.tabs[0].path.as_ref().unwrap().clone();
    fs::remove_file(&gone).unwrap();
    s.recent.push(gone);
    d.seed(&s);
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    assert!(a.journal.loading.is_some());
    run_posted(&mut a, |a| a.journal.loading.is_none() && a.tab().buf.state == State::Ready);
    assert_eq!((a.active, a.tabs.len()), (1, 3));
    assert!(a.strip.single && !a.recent_files.on && a.recent_files.files.is_empty());
    assert_eq!(a.gfx.font_size, 19.0);
    for i in [0, 2] {
        assert!(a.tabs[i].buf.parked.is_some());
        assert!(a.tabs[i].buf.source.is_empty());
        assert_eq!(a.tabs[i].buf.opening, 0);
        assert_eq!(a.tabs[i].mark, s.tabs[i].mark);
    }
    assert_eq!((a.tab().view.caret, a.tab().view.anchor), (9, 6));
    assert!(a.tab().buf.can_save());
    let active = a.id();
    a.activate_at(0);
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none());
    assert!(a.tab().buf.parked.is_some() && a.tab().buf.message.contains("F5"));
    assert!(!a.tab().buf.can_save());
    a.activate(active);
    a.set_color(5);
    a.quit_asked();
    assert!(!a.may_quit());
    assert!(a.journal.writing);
    // A command while writing cancels this exit and leaves the later change.
    a.carry_on();
    a.set_color(4);
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(!a.may_quit());
    a.quit_asked();
    assert!(!a.may_quit());
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(a.may_quit() && !a.journal.failed);
    watch::unwatch(active);
    drop(a);
    let loaded = Store::at(d.0.clone()).unwrap().load();
    assert_eq!(loaded.session.tabs[1].mark.color, 4);
    assert_eq!(loaded.session.active, 1);
    assert!(loaded.session.recent.is_empty());
    assert_eq!(loaded.session.tabs[0].stamp, s.tabs[0].stamp);
}

#[test]
fn pending_local_open_and_reopen_preserve_scope_through_a_checkpoint() {
    let _one = posted_alone();
    let d = Area::new();
    let path = PathBuf::from(d.entry(1).path.unwrap());
    let mut a = app();
    a.open_requested(path.clone(), crate::instance::Destination { local_only: true, ..Default::default() });
    let entry = a.tab().session_entry().unwrap().unwrap();
    assert!(entry.local_only);
    assert_eq!(entry.path.as_deref(), path.to_str());
    a.close_tab(a.id());
    a.reopen();
    assert_eq!(a.tab().buf.wanted(), Some(&path));
    let reopened = a.tab().session_entry().unwrap().unwrap();
    assert!(reopened.local_only);
    d.seed(&Session { tabs: vec![reopened], ..Default::default() });
    run_posted(&mut a, |a| a.tab().buf.path.as_ref() == Some(&path) && a.tab().buf.state == State::Ready);
    assert!(a.tab().buf.local_only);
    watch::unwatch(a.id());
    drop(a);

    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert!(a.tab().buf.local_only);
    watch::unwatch(a.id());
}

#[test]
fn a_local_request_selects_a_checked_dormant_tab_without_opening_a_second_copy() {
    let _one = posted_alone();
    let d = Area::new();
    let entry = d.entry(1);
    let file = PathBuf::from(entry.path.as_ref().unwrap());
    let mut a = app();
    a.push(Cmd::Insert("keep".into(), EditKind::Typing));
    a.merge_tabs(&Session { tabs: vec![entry], ..Default::default() });
    let other = a.tabs[1].id;
    a.open_requested(file.clone(), crate::instance::Destination { local_only: true, ..Default::default() });
    run_posted(&mut a, |a| a.id() == other && a.tab().buf.state == State::Ready);
    assert_eq!(a.tabs.len(), 2);
    assert!(a.tab().buf.local_only);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&file));
    assert_eq!(a.tabs[0].buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"keep");
    watch::unwatch(other);
}

#[test]
fn a_local_request_does_not_follow_a_redirect_through_an_older_session_tab() {
    let _one = posted_alone();
    let d = Area::new();
    let dir = d.0.join("data");
    let link = d.0.join("link");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("test.txt"), "unrequested").unwrap();
    files::tests::junction(&link, &dir);
    let path = link.join("test.txt");
    let mut a = app();
    let first = a.id();
    a.push(Cmd::Insert("keep".into(), EditKind::Typing));
    let entry = Entry { path: Some(spelling(&path).unwrap()), ..Default::default() };
    a.merge_tabs(&Session { tabs: vec![entry], ..Default::default() });
    a.open_requested(path, crate::instance::Destination { local_only: true, ..Default::default() });
    run_posted(&mut a, |a| !a.modals.is_empty());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Error(s)) if s.contains("無法確認本機位置")));
    assert_eq!(a.id(), first);
    assert_eq!(a.tabs.len(), 2);
    assert!(a.tabs[1].buf.parked.is_some() && a.tabs[1].buf.wanted().is_none());
    assert!(!a.tabs[1].buf.local_only);
    fs::remove_dir(link).unwrap();
}

#[test]
fn input_and_composition_win_over_a_late_session() {
    for ime in [false, true] {
        let mut a = app();
        let first = a.id();
        if ime {
            a.tab_mut().view.comp = Some((vec![0x4e2d], 0));
        } else {
            a.push(Cmd::Insert("kept".into(), EditKind::Typing));
        }
        let entry = Entry { path: Some(r"C:\mock\deferred.txt".into()), ..Default::default() };
        a.apply_session(&Session { tabs: vec![entry], ..Default::default() }, Settings::default());
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.id(), first);
        assert!(a.tabs[1].buf.parked.is_some() && a.tabs[1].buf.wanted().is_none());
        if ime {
            assert!(a.tab().view.comp.is_some());
        } else {
            assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, Access::Cached).unwrap(), b"kept");
        }
    }
}

#[test]
fn a_modified_file_never_receives_pending_input_at_an_old_offset() {
    let _one = posted_alone();
    let d = Area::new();
    let e = d.entry(0);
    let p = e.path.clone().unwrap();
    d.seed(&Session { tabs: vec![e], ..Default::default() });
    fs::write(&p, b"changed").unwrap();
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none());
    a.push(Cmd::Insert("draft".into(), EditKind::Typing));
    run_posted(&mut a, |a| a.tabs[0].buf.wanted().is_none());
    assert!(a.tabs[0].buf.parked.is_some() && !a.tabs[0].buf.can_save());
    assert_eq!(a.tabs.len(), 2);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none());
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 5, Access::Cached).unwrap(), b"draft");
    assert_eq!(fs::read(&p).unwrap(), b"changed");
}

#[test]
fn offsets_cannot_split_a_bom_multibyte_character_crlf_or_surrogate_pair() {
    let utf8 = Source::from_bytes("\u{feff}中文\r\nx".as_bytes().to_vec(), Enc::Utf8);
    let s = Snapshot::from_source(utf8, Enc::Utf8);
    assert_eq!(restore::position(&s, 3, (5, 1, 8)), Some((0, 3, 6)));
    assert_eq!(restore::position(&s, 3, (99, 10, 10)), Some((11, 9, 9)));
    let utf16 = Source::from_bytes(Enc::Utf16Le.encode("\u{feff}🎨測試").unwrap(), Enc::Utf16Le);
    let s = Snapshot::from_source(utf16, Enc::Utf16Le);
    assert_eq!(restore::position(&s, 2, (5, 4, 7)), Some((0, 2, 6)));
}

#[test]
fn an_exit_failure_requires_explicit_consent_each_time() {
    let _one = posted_alone();
    let d = Area::new();
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none());
    for proceed in [false, true] {
        a.quit_asked();
        crate::resources::starved(|| assert!(!a.may_quit()));
        let m = a.next_question(None).ok().unwrap();
        assert!(matches!(m.ask, Ask::SessionError(_)) && a.present(m.tab, &m.ask));
        a.journal.checked = None;
        assert!(!a.checkpoint(false) && !a.journal.writing);
        if proceed {
            a.answer(|a| a.allow_failed_exit());
        } else {
            a.answer(|a| a.carry_on());
        }
        assert_eq!(a.may_quit(), proceed);
        assert!(!a.journal.writing && a.modals.is_empty());
    }
}

#[test]
fn command_line_uses_the_dormant_entry_even_if_missing() {
    let _one = posted_alone();
    for missing in [false, true] {
        let d = Area::new();
        let mut e = d.entry(0);
        e.mark.color = 3;
        let path = PathBuf::from(e.path.clone().unwrap());
        d.seed(&Session { tabs: vec![e.clone(), d.entry(1)], active: 1, ..Default::default() });
        if missing {
            fs::remove_file(&path).unwrap();
        }
        let mut a = app();
        a.journal.initial.push(path.clone());
        a.begin_session(Some(d.0.clone()));
        run_posted(&mut a, |a| a.journal.loading.is_none() && a.tab().buf.wanted().is_none());
        assert_eq!(a.tabs.len(), 2);
        assert_eq!(a.tab().file(), Some(&path));
        assert_eq!(a.tab().mark, e.mark);
        assert_eq!(a.tab().buf.parked.is_some(), missing);
        assert_eq!((a.tab().view.caret, a.tab().view.anchor), (9, 6));
        assert_eq!(a.tabs[1].buf.opening, 0);
        watch::unwatch(a.id());
    }
}

#[test]
fn the_launch_file_is_delivered_even_if_the_session_lock_is_busy() {
    let _one = posted_alone();
    let d = Area::new();
    let _held = Store::at(d.0.clone()).unwrap();
    let path = PathBuf::from(d.entry(1).path.unwrap());
    let mut a = app();
    a.journal.initial.push(path.clone());
    let _wait = ShortLockWait::new();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none() && a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tab().file(), Some(&path));
    assert!(a.journal.store.is_none());
    watch::unwatch(a.id());
}

#[test]
fn a_briefly_held_session_is_waited_for_and_merged_with_what_was_typed() {
    let _one = posted_alone();
    let d = Area::new();
    let s = Session { tabs: vec![d.entry(1), d.entry(2)], ..Default::default() };
    d.seed(&s);
    let state = d.0.join("FastEdit").join("state");
    let files = || {
        let mut all: Vec<_> = fs::read_dir(&state).unwrap().map(|f| f.unwrap().file_name()).collect();
        all.sort();
        all.into_iter().map(|n| {
            let data = (n != files::store::LOCK).then(|| fs::read(state.join(&n)).unwrap());
            (n, data)
        }).collect::<Vec<_>>()
    };
    let before = files();
    let held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.waiting);
    assert_eq!(a.journal.notice(), Some("正在等候工作階段"));
    a.push(Cmd::Insert("typed".into(), EditKind::Typing));
    let typed = a.id();
    assert!(!a.checkpoint(false) && a.journal.store.is_none());
    // Compare every name, and the bytes of all but our exclusive lock.
    assert_eq!(files(), before);
    drop(held);
    run_posted(&mut a, |a| a.journal.loading.is_none());
    assert_eq!((a.tabs.len(), a.id()), (3, typed));
    assert!(a.tab().buf.doc.dirty() && a.journal.store.is_some() && a.journal.notice().is_none());
    a.checkpoint(true);
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(a.tab().buf.protected());
    watch::unwatch(a.id());
}

#[test]
fn giving_up_on_the_session_stays_visible() {
    let _one = posted_alone();
    let d = Area::new();
    let _held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    let _wait = ShortLockWait::new();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none());
    a.kept = Some("另一個訊息".into());
    a.tab_mut().buf.message = "再一個".into();
    assert_eq!(a.journal.notice(), Some("⚠ 這次執行沒有備份"));
}

#[test]
fn closing_ends_the_wait_and_still_asks_about_what_was_typed() {
    let _one = posted_alone();
    let d = Area::new();
    let s = Session { tabs: vec![d.entry(1)], ..Default::default() };
    d.seed(&s);
    let mut held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.waiting);
    a.push(Cmd::Insert("typed".into(), EditKind::Typing));
    let asked = Instant::now();
    a.quit_asked();
    assert!(!a.quit);
    run_posted(&mut a, |a| a.journal.loading.is_none());
    assert!(asked.elapsed() < Duration::from_secs(5));
    assert!(!a.quit && a.journal.store.is_none() && a.journal.notice() == Some("⚠ 這次執行沒有備份"));
    assert!(a.modals.iter().any(|m| matches!(m.ask, Ask::Dirty(_))));
    assert_eq!(held.load().session, s);
}

#[test]
fn launch_files_do_not_wait_for_a_held_session_and_are_not_opened_twice() {
    let _one = posted_alone();
    let d = Area::new();
    let mut saved = d.entry(1);
    saved.mark.color = 3;
    let path = PathBuf::from(saved.path.clone().unwrap());
    // Long enough for a position far down, in an encoding that has to be chosen.
    let bytes = Enc::Big5.encode(&"中文abc\r\n".repeat(200)).unwrap();
    fs::write(&path, &bytes).unwrap();
    saved.stamp = Some(Stamp::of_path(&path).unwrap().into());
    saved.enc = Some(Enc::Big5);
    (saved.top, saved.caret, saved.anchor) = (900, 904, 900);
    d.seed(&Session { tabs: vec![saved, d.entry(2)], ..Default::default() });
    let held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    a.journal.initial.push(path.clone());
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.path.is_some() && a.tab().buf.state == State::Ready);
    assert!(a.journal.loading.is_some() && a.journal.store.is_none());
    let opened = a.id();
    let token = a.tab().buf.token;
    assert!(watch::registered(opened, token, &path));
    a.tab_mut().buf.read_only = true;
    drop(held);
    run_posted(&mut a, |a| a.journal.loading.is_none() && a.tab().buf.state == State::Ready);
    assert_eq!(a.tabs.len(), 2);
    assert!(a.id() != opened && a.at(opened).is_none());
    assert!(!watch::registered(opened, token, &path));
    assert!(a.tab().buf.read_only);
    assert_eq!(a.tab().file(), Some(&path));
    assert_eq!(a.tabs.iter().filter(|t| t.file() == Some(&path)).count(), 1);
    assert_eq!(a.tab().mark.color, 3);
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
    assert_eq!((a.tab().view.top, a.tab().view.caret, a.tab().view.anchor), (900, 904, 900));
    assert_eq!(a.tab().buf.doc.snapshot().len(), bytes.len() as u64);
    watch::unwatch(a.id());
}

#[test]
fn a_launch_file_used_during_the_wait_is_not_replaced() {
    let _one = posted_alone();
    let changes: [fn(&mut App); 2] = [
        |a| a.tab_mut().view.caret += 3,
        // As reading it again in a chosen encoding does.
        |a| {
            let (doc, source) = (Document::new(a.tab().buf.doc.snapshot().clone()), a.tab().buf.source.clone());
            a.tab_mut().replace_bytes(doc, source);
        },
    ];
    for change in changes {
        let d = Area::new();
        let mut saved = d.entry(1);
        saved.mark.color = 3;
        let path = PathBuf::from(saved.path.clone().unwrap());
        d.seed(&Session { tabs: vec![saved], ..Default::default() });
        let held = Store::at(d.0.clone()).unwrap();
        let mut a = app();
        a.journal.initial.push(path);
        a.begin_session(Some(d.0.clone()));
        run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.path.is_some() && a.tab().buf.state == State::Ready);
        let opened = a.id();
        change(&mut a);
        drop(held);
        run_posted(&mut a, |a| a.journal.loading.is_none());
        assert_eq!((a.tabs.len(), a.id()), (1, opened));
        assert_eq!(a.tab().mark.color, 3);
        watch::unwatch(opened);
    }
}

#[test]
fn many_launch_files_are_still_asked_about_during_the_wait() {
    let _one = posted_alone();
    let d = Area::new();
    let _held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    a.journal.initial = (0..=fastedit_core::tabs::ASK_ABOVE).map(|n| d.0.join(n.to_string())).collect();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| !a.modals.is_empty());
    assert!(a.journal.loading.is_some() && a.tabs.len() == 1);
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::ManyFiles(f)) if f.len() == fastedit_core::tabs::ASK_ABOVE + 1));
    a.quit_asked();
    run_posted(&mut a, |a| a.journal.loading.is_none());
}

#[test]
fn settings_and_recent_actions_during_load_survive_the_read() {
    let _one = posted_alone();
    let d = Area::new();
    let p = d.entry(0).path.unwrap();
    {
        let mut store = Store::at(d.0.clone()).unwrap();
        store.write_session(&Session { recent: vec![p], ..Default::default() }).unwrap();
        store.write_settings(&Settings::default()).unwrap();
    }
    let mut a = app();
    a.begin_session(Some(d.0.clone()));
    a.toggle_recent();
    a.toggle_rows();
    a.zoom(3.0);
    let font = a.gfx.font_size;
    run_posted(&mut a, |a| a.journal.loading.is_none());
    assert!(a.strip.single && !a.recent_files.on && a.recent_files.files.is_empty());
    assert_eq!(a.gfx.font_size, font);
    a.toggle_recent();
    assert!(!a.checkpoint(true));
    run_posted(&mut a, |a| !a.journal.writing);
    assert!(!a.journal.failed);
    let records = a.journal.store.as_ref().unwrap().lock().unwrap().generations().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|s| s.recent.is_empty()));
}

#[test]
fn a_confirmed_encoding_survives_while_the_line_index_is_incomplete() {
    let mut t = Tab::dormant(&Entry { path: Some(r"C:\mock\large".into()), enc: Some(Enc::Big5), ..Default::default() });
    t.buf.parked = None;
    assert_eq!(t.buf.state, State::Loading);
    assert_eq!(t.session_entry().unwrap().unwrap().enc, Some(Enc::Big5));
    t.buf.guessing = true;
    assert_eq!(t.session_entry().unwrap().unwrap().enc, None);
}

#[test]
fn losing_the_writer_lock_or_thread_does_not_touch_the_session() {
    let _one = posted_alone();
    let d = Area::new();
    let s = Session { tabs: vec![d.entry(1)], ..Default::default() };
    d.seed(&s);
    let mut held = Store::at(d.0.clone()).unwrap();
    let mut a = app();
    let _wait = ShortLockWait::new();
    a.begin_session(Some(d.0.clone()));
    run_posted(&mut a, |a| a.journal.loading.is_none());
    assert!(a.kept.as_ref().unwrap().contains("獨立視窗"));
    assert!(a.journal.store.is_none() && a.checkpoint(true));
    assert_eq!(held.load().session, s);
    drop(held);
    let mut b = app();
    crate::resources::starved(|| b.begin_session(Some(d.0.clone())));
    assert!(b.journal.loading.is_none() && b.journal.store.is_none() && b.kept.is_some());
    assert_eq!(Store::at(d.0.clone()).unwrap().load().session, s);
}

#[test]
fn another_reason_a_tab_is_not_recorded_is_said_too() {
    let mut a = app();
    let id = a.tab().id;
    a.say_unrecorded(&[(id, "原因甲")]);
    assert_eq!(a.tab().buf.message, "原因甲");
    a.tab_mut().buf.message.clear();
    a.say_unrecorded(&[(id, "原因甲")]);
    assert_eq!(a.tab().buf.message, "");
    a.say_unrecorded(&[(id, "原因乙")]);
    assert_eq!(a.tab().buf.message, "原因乙");
}

#[test]
fn files_opened_before_a_full_session_was_read_give_way_to_it() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let full = MAX_TABS - SPARE_TABS;
    let entry = |i| Entry { path: Some(format!(r"C:\saved\{i}.txt")), ..Default::default() };
    let session = Session { tabs: (0..full - 1).map(entry).collect(), ..Default::default() };
    let mut a = app();
    a.tab_mut().buf.path = Some(r"C:\early\first.txt".into());
    let first = a.id();
    let open = |a: &mut App, path: &str| {
        let id = a.add_tab();
        let n = a.at(id).unwrap();
        a.tabs[n].buf.path = Some(path.into());
        id
    };
    let edited = open(&mut a, r"C:\early\edited.txt");
    let n = a.at(edited).unwrap();
    a.tabs[n].buf.doc.edit(0, 0, b"typed", 0, EditKind::Single);
    let late = open(&mut a, r"C:\early\late.txt");
    a.merge_tabs(&session);
    // The session had room for one more, and what was typed has the first claim on it.
    assert_eq!(a.tabs.len(), full);
    assert!(a.at(edited).is_some() && a.at(late).is_none() && a.at(first).is_none());
    assert_eq!(a.modals.len(), 1);
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Error(s)) if s.contains("最多同時開啟")));
}

#[test]
fn a_background_failure_is_scoped_to_the_call_even_when_it_panics() {
    let before = background::FAIL.get();
    let observed = std::sync::atomic::AtomicBool::new(false);
    let failed = std::panic::catch_unwind(|| {
        crate::resources::starved(|| {
            observed.store(background::FAIL.get(), Ordering::Relaxed);
            panic!("a failed test");
        });
    });
    assert!(failed.is_err());
    assert!(observed.load(Ordering::Relaxed));
    assert_eq!(background::FAIL.get(), before);
}

#[test]
fn a_case_conflict_cannot_put_a_saved_draft_over_a_newly_opened_file() {
    let d = Area::new();
    for backup in [None, Some([7; 16])] {
        let mut a = app();
        let first = a.id();
        let current = d.0.join("A.txt");
        let saved = d.0.join("a.txt");
        a.tab_mut().buf.path = Some(current.clone());
        a.journal.early.push(current.clone());
        let entry = Entry {
            path: Some(saved.to_str().unwrap().into()), enc: Some(Enc::Utf8), backup,
            mark: Mark { pinned: true, color: 1 }, ..Default::default()
        };
        a.merge_tabs(&Session { tabs: vec![entry], ..Default::default() });
        assert_eq!(a.id(), first);
        assert_eq!(a.tab().buf.path.as_ref(), Some(&current));
        assert_eq!(a.tab().mark, Mark::default());
        assert_eq!(a.tabs.len(), 1 + usize::from(backup.is_some()));
        if backup.is_some() {
            let other = a.tabs.iter().find(|t| t.id != first).unwrap();
            assert!(other.buf.path.is_none() && other.buf.dormant_draft());
            assert!(other.buf.stamp.is_none() && other.buf.digest.is_none());
        }
    }
}

#[test]
fn a_read_only_early_tab_retains_its_choice_and_a_composing_tab_cannot_be_replaced() {
    let _one = posted_alone();
    let d = Area::new();
    for draft in [false, true] {
        for composing in [false, true] {
            let mut entry = d.entry(3);
            let path = PathBuf::from(entry.path.as_ref().unwrap());
            entry.backup = draft.then_some([3; 16]);
            let mut a = app();
            let first = a.id();
            a.journal.early.push(path.clone());
            a.tab_mut().buf.path = Some(path.clone());
            a.tab_mut().buf.read_only = true;
            if composing {
                a.tab_mut().view.comp = Some((vec![0x4e2d], 0));
            }
            a.merge_tabs(&Session { tabs: vec![entry], ..Default::default() });
            assert!(a.tab().buf.read_only);
            assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
            assert_eq!(a.tab().view.comp.is_some(), composing);
            if composing {
                assert_eq!(a.id(), first);
                assert_eq!(a.tabs.len(), if draft { 2 } else { 1 });
                if draft {
                    assert!(a.tabs[1].buf.dormant_draft() && a.tabs[1].buf.path.is_none());
                }
            } else {
                assert_eq!(a.tabs.len(), 1);
                assert_eq!(a.tab().buf.dormant_draft(), draft);
            }
        }
    }
}

#[test]
fn a_read_only_early_tab_is_not_discarded_to_make_room_for_other_files() {
    use fastedit_core::session::{MAX_TABS, SPARE_TABS};
    let mut a = app();
    let first = a.id();
    a.tab_mut().buf.path = Some(r"C:\early\kept.txt".into());
    a.tab_mut().buf.read_only = true;
    let other = a.add_tab();
    let i = a.at(other).unwrap();
    a.tabs[i].buf.path = Some(r"C:\early\other.txt".into());
    let tabs = (0..MAX_TABS - SPARE_TABS - 1)
        .map(|n| Entry { path: Some(format!(r"C:\saved\{n}.txt")), ..Default::default() }).collect();
    a.active = i;
    a.merge_tabs(&Session { tabs, ..Default::default() });
    assert!(a.at(other).is_none() && a.at(first).is_some());
    assert_eq!(a.tabs.len(), MAX_TABS - SPARE_TABS);
}

#[test]
fn no_backup_setting_can_be_changed_before_the_session_has_been_installed() {
    let _one = posted_alone();
    let d = Area::new();
    for backup in [true, false] {
        let mut held = Store::at(d.0.clone()).unwrap();
        held.load();
        held.write_settings(&Settings { backup, ..Default::default() }).unwrap();
        let mut a = app();
        a.begin_session(Some(d.0.clone()));
        run_posted(&mut a, |a| a.journal.waiting);
        assert!(!a.can_change_backup());
        a.set_backup(!backup);
        assert!(!a.journal.writing && !a.journal.purge_backups);
        drop(held);
        run_posted(&mut a, |a| !a.journal.starting());
        assert!(a.can_change_backup());
        assert_eq!(a.backup_enabled(), backup);
    }
}

#[test]
fn making_room_counts_the_longest_lossy_path_but_keeps_the_last_tab() {
    use std::os::windows::ffi::OsStringExt;
    let mut a = app();
    a.recent_files.set_on(true);
    a.recent_files.files.push("x".repeat(fastedit_core::session::MAX_BYTES).into());
    let first = a.id();
    a.tab_mut().buf.path = Some("first".into());
    let (_, before) = a.room().used();
    let other = a.add_tab();
    let pending = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]);
    a.tabs[1].buf.path = Some("z".into());
    a.tabs[1].buf.pretend_opening(pending.clone().into(), false);
    assert_eq!(a.room().used().1 - before, pending.to_string_lossy().len());
    a.make_room(&[first, other]);
    assert_eq!((a.tabs.len(), a.id(), a.room().used().1), (1, first, before));
    assert_eq!(a.modals.len(), 1);
}

#[test]
fn a_large_session_tab_restores_position_then_asks_before_applying_queued_text() {
    use std::io::Write;
    let _one = posted_alone();
    let d = Area::new();
    let path = d.0.join("large.txt");
    let mut file = fs::File::create_new(&path).unwrap();
    file.write_all(b"abc\r\ndef\r\n").unwrap();
    file.set_len(fastedit_core::SMALL_FILE + 1).unwrap();
    drop(file);
    let entry = Entry {
        path: Some(spelling(&path).unwrap()),
        stamp: Some(Stamp::of_path(&path).unwrap().into()),
        enc: Some(Enc::Utf8),
        top: 5,
        caret: 8,
        anchor: 6,
        ..Default::default()
    };
    let mut a = app();
    a.merge_tabs(&Session { tabs: vec![entry], ..Default::default() });
    a.resume_file();
    assert!(a.tab().buf.wanted().is_some());
    a.push(Cmd::Insert("queued".into(), EditKind::Typing));
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state != State::Loading);
    a.pump();
    let t = a.tab();
    assert!(t.buf.parked.is_none() && t.buf.wanted().is_none() && !t.buf.doc.dirty());
    assert_eq!((t.buf.state, t.buf.doc.snapshot().enc), (State::ReadOnly, Enc::Utf8));
    assert_eq!((t.view.top, t.view.caret, t.view.anchor), (5, 8, 6));
    assert!(matches!(t.view.queue.front(), Some(Cmd::Insert(s, _)) if s == "queued"));
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::Copy)));
    assert_eq!(t.buf.doc.snapshot().read(0, 8, Access::Block).unwrap(), b"abc\r\ndef");
    watch::unwatch(t.id);
}

#[test]
fn cancelling_a_queued_restore_leaves_the_next_request_to_complete() {
    let _one = posted_alone();
    let d = Area::new();
    let first = d.entry(1);
    let next = d.entry(2);
    let mut a = app();
    let held = Arc::new(Mutex::new(()));
    let block = held.lock().unwrap();
    let gate = held.clone();
    background::scan_job(Path::new(first.path.as_ref().unwrap()), 0, false, move || drop(gate.lock())).unwrap();
    a.merge_tabs(&Session { tabs: vec![first], ..Default::default() });
    a.resume_file();
    let id = a.id();
    let old = a.tab().buf.cancel.clone();
    assert!(a.tab().buf.wanted().is_some());
    a.remove_tabs(&[id], id);
    assert!(old.load(Ordering::Relaxed) && a.at(id).is_none());
    a.merge_tabs(&Session { tabs: vec![next.clone()], ..Default::default() });
    a.resume_file();
    assert_eq!(a.tab().buf.wanted().map(|p| p.as_path()), next.path.as_deref().map(Path::new));
    drop(block);
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && Arc::strong_count(&old) == 1);
    let t = a.tab();
    assert_ne!(t.id, id);
    assert_eq!(t.buf.state, State::Ready);
    assert_eq!(t.buf.path.as_deref(), next.path.as_deref().map(Path::new));
    assert!(t.buf.parked.is_none() && a.modals.is_empty());
    watch::unwatch(t.id);
}
