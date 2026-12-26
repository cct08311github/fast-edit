use super::*;
use crate::app::Ask;
use crate::edit::Cmd;
use crate::instance::Listener;
use crate::session::tests::Area;
use crate::watch;
use crate::window::{posted_alone, run_posted};
use fast_protocol::{Action, FileRef, Receiver};
use fastedit_core::{session::Session, EditKind, Enc, Snapshot, Source};
use std::fs;
use std::sync::atomic::AtomicBool;

fn request(from: &Path, to: &Path) -> Moved {
    Moved { from: FileRef::new(from.to_str().unwrap()), to: FileRef::new(to.to_str().unwrap()) }
}

fn other_volume(s: &mut Stamp) {
    let (volume, _) = s.identity.as_mut().unwrap();
    *volume = if *volume == 1 { 2 } else { 1 };
}

fn counts(answer: Answer, followed: usize, kept: usize) {
    let code = if followed == 0 && kept > 0 { Code::CHECK_FAILED } else { Code::TAKEN };
    assert_eq!(answer.code, code);
    assert_eq!(answer.result["followed"], followed);
    assert_eq!(answer.result["kept"], kept);
}

fn opened(a: &mut App, path: &Path) {
    a.open_file(path.to_owned());
    run_posted(a, |a| a.tab().buf.state == State::Ready && a.tab().buf.wanted.is_none());
    assert_eq!(a.tab().buf.path.as_deref(), Some(path));
}

fn plan(a: &App, req: &Moved) -> Vec<Checked> {
    let mut pins = Vec::new();
    check(req, rows(a).unwrap(), Instant::now() + WAIT, &mut pins).unwrap()
}

fn run(a: &mut App, req: Moved) -> Answer {
    let worker = std::thread::spawn(move || Listener.take(Action::Moved(req)));
    run_posted(a, |_| worker.is_finished());
    worker.join().unwrap()
}

#[test]
fn unknown_or_contradictory_identity_and_encryption_downgrades_do_not_pass() {
    let mut req = request(Path::new(r"C:\old"), Path::new(r"C:\new"));
    let s = Stamp { id: (5, 7), identity: Some((5, [7; 16])), len: 3, modified: 4, encrypted: true };
    let test = |from, to| verify(&req, true, String::new(), from, to).is_some();
    assert!(test(s, s));
    for id in [None, Some((0, [7; 16])), Some((5, [255; 16])), Some((5, [8; 16]))] {
        let bad = Stamp { identity: id, ..s };
        assert!(!test(s, bad) && !test(bad, s));
    }
    let mut cross = s;
    other_volume(&mut cross);
    assert!(test(s, cross));
    assert!(!test(s, Stamp { modified: 5, ..cross }));
    assert!(!test(s, Stamp { len: 2, ..cross }));
    assert!(!test(s, Stamp { encrypted: false, ..cross }));
    assert!(!test(s, Stamp { encrypted: false, ..s }));
    req.from.volume = Some(format!("{:016x}", 5));
    req.from.file_id = Some("08".repeat(16));
    assert!(verify(&req, true, String::new(), s, s).is_none());
    assert!(verify(&req, false, String::new(), s, s).is_some());
    req.from.file_id = Some("07".repeat(16));
    req.to = req.from.clone();
    assert!(verify(&req, true, String::new(), s, s).is_some());
    assert!(verify(&req, true, String::new(), s, cross).is_none());
}

#[test]
fn moving_a_folder_checks_each_tab_preserves_edits_and_never_moves_a_similar_prefix() {
    let _one = posted_alone();
    let dir = Area::new();
    let (old, new, unrelated) = (dir.0.join("a"), dir.0.join("b"), dir.0.join("ab"));
    for folder in [&old, &new, &unrelated] {
        fs::create_dir(folder).unwrap();
    }
    let mut a = App::new(Default::default(), 96.0).unwrap();
    for path in [old.join("first"), old.join("second"), unrelated.join("third")] {
        fs::write(&path, b"saved").unwrap();
        opened(&mut a, &path);
    }
    a.activate(a.tabs[0].id);
    a.push(Cmd::Insert("x".into(), EditKind::Single));
    let before = a.tab().buf.doc.snapshot().clone();
    fs::rename(old.join("first"), new.join("first")).unwrap();
    fs::write(new.join("second"), b"saved").unwrap();
    counts(run(&mut a, request(&old, &new)), 1, 1);
    assert_eq!(a.tabs[0].buf.path.as_ref(), Some(&new.join("first")));
    assert_eq!(a.tabs[1].buf.path.as_ref(), Some(&old.join("second")));
    assert_eq!(a.tabs[2].buf.path.as_ref(), Some(&unrelated.join("third")));
    assert!(a.tab().buf.doc.snapshot().same_as(&before) && a.tab().buf.doc.dirty());
    assert!(a.tab_mut().buf.doc.undo(1).is_some());
    assert!(!a.tab().buf.doc.dirty());
    counts(run(&mut a, request(&old, &new)), 0, 1);
    counts(run(&mut a, request(&dir.0.join("none"), &new)), 0, 0);
    for t in &a.tabs {
        watch::unwatch(t.id);
    }
}

#[test]
fn saves_and_new_owners_are_checked_again_after_the_disk_answer() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let old = PathBuf::from(dir.entry(1).path.unwrap());
    let new = dir.0.join("new");
    opened(&mut a, &old);
    fs::rename(&old, &new).unwrap();
    let req = request(&old, &new);
    let ready = plan(&a, &req);
    assert!(ready[0].target.is_some());
    a.tab_mut().buf.saving = true;
    counts(apply(&mut a, ready), 0, 1);
    let busy = plan(&a, &req);
    a.tab_mut().buf.saving = false;
    counts(apply(&mut a, busy), 0, 1);
    let ready = plan(&a, &req);
    a.add_tab();
    a.tabs[1].buf.saving_to = Some(new.clone());
    counts(apply(&mut a, ready), 0, 1);
    a.tabs[1].buf.saving_to = None;
    a.tabs[1].buf.path = Some(dir.0.join("alias"));
    a.tabs[1].buf.stamp = a.tabs[0].buf.stamp;
    counts(run(&mut a, req), 0, 1);
    assert_eq!(a.tabs[0].buf.path.as_ref(), Some(&old));
    watch::unwatch(a.id());
}

#[test]
fn a_cross_volume_save_waits_for_the_saved_revision_not_the_dirty_text() {
    let _one = posted_alone();
    for (mismatch, typing) in [(false, false), (true, false), (false, true)] {
        let dir = Area::new();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let old = dir.0.join("first");
        let new = dir.0.join("second");
        fs::write(&old, b"base").unwrap();
        opened(&mut a, &old);
        a.push(Cmd::Insert("x".into(), EditKind::Single));
        let target = if mismatch { b"else" } else { b"base" };
        fs::write(&new, target).unwrap();
        // Simulate two volumes with equal sizes and last-write times.
        let mut fake = Stamp::of_path(&new).unwrap();
        other_volume(&mut fake);
        a.tab_mut().buf.stamp = Some(fake);
        let ready = plan(&a, &request(&old, &new));
        counts(apply(&mut a, ready), 1, 0);
        assert!(a.tab().buf.comparing && a.tab().buf.confirm_original);
        a.save(a.id(), None, false);
        assert!(a.tab().buf.saving && a.modals.is_empty());
        assert_eq!(fs::read(&new).unwrap(), target);
        if typing {
            a.push(Cmd::Insert("y".into(), EditKind::Single));
        }
        run_posted(&mut a, |a| !a.tab().buf.saving);
        assert!(!a.tab().buf.comparing);
        if mismatch {
            assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == new));
        } else {
            assert!(a.modals.is_empty());
        }
        let untouched = mismatch || typing;
        assert_eq!(a.tab().buf.doc.dirty(), untouched);
        let expected: &[u8] = if untouched { target } else { b"xbase" };
        assert_eq!(fs::read(&new).unwrap(), expected);
        assert_eq!(fs::read(&old).unwrap(), b"base");
        assert_eq!(a.tab().buf.stamp, Some(Stamp::of_path(&new).unwrap()));
        watch::unwatch(a.id());
    }
}

#[test]
fn a_missing_saved_revision_and_an_alias_cannot_authorize_an_overwrite() {
    let _one = posted_alone();
    let dir = Area::new();
    let old = PathBuf::from(dir.entry(3).path.unwrap());
    let new = dir.0.join("after");
    let alias = dir.0.join("alias");
    let mut a = App::new(Default::default(), 96.0).unwrap();
    opened(&mut a, &old);
    a.tab_mut().buf.doc.unsaved();
    other_volume(a.tab_mut().buf.stamp.as_mut().unwrap());
    fs::rename(&old, &new).unwrap();
    fs::hard_link(&new, &alias).unwrap();
    counts(run(&mut a, request(&old, &new)), 1, 0);
    assert!(!a.tab().buf.comparing && a.tab().buf.confirm_original);
    a.save(a.id(), Some(alias.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.saving);
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == alias));
    assert!(a.tab().buf.doc.dirty());
    watch::unwatch(a.id());
}

#[test]
fn block_comparison_checks_the_last_byte_and_refuses_cancellation() {
    let dir = Area::new();
    let file = dir.0.join("compare");
    let mut original = vec![0xff; 700_001];
    fs::write(&file, &original).unwrap();
    let stamp = Stamp::of_path(&file).unwrap();
    for same in [true, false] {
        let source = Source::from_bytes(original.clone(), Enc::Utf8);
        let snap = Snapshot::from_source(source, Enc::Utf8);
        assert_eq!(compare::same(&snap, &file, stamp, &AtomicBool::new(false)).unwrap(), same);
        assert!(!compare::same(&snap, &file, stamp, &AtomicBool::new(true)).unwrap());
        *original.last_mut().unwrap() = 0;
    }
}

#[test]
fn unread_drafts_are_never_relabelled_and_a_late_efs_change_releases_the_save() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let old = PathBuf::from(dir.entry(2).path.unwrap());
    let new = dir.0.join("dest");
    opened(&mut a, &old);
    a.push(Cmd::Insert("x".into(), EditKind::Single));
    other_volume(a.tab_mut().buf.stamp.as_mut().unwrap());
    fs::rename(&old, &new).unwrap();
    let before = fs::read(&new).unwrap();
    let mut ready = plan(&a, &request(&old, &new));
    let item = &mut ready[0];
    let target = item.target.as_mut().unwrap();
    target.stamp.encrypted = true;
    assert!(!Taken::default().reserve(&item.row, target, true));
    assert!(Taken::default().reserve(&item.row, target, false));
    target.stamp.encrypted = false;
    counts(apply(&mut a, ready), 1, 0);
    a.save(a.id(), None, false);
    assert!(a.tab().buf.comparing && a.tab().buf.saving);
    a.tab_mut().buf.stamp.as_mut().unwrap().encrypted = true;
    run_posted(&mut a, |a| !a.tab().buf.comparing && !a.tab().buf.saving);
    assert!(a.tab().buf.confirm_original && !a.tab().buf.saving);
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == new));
    assert_eq!(fs::read(&new).unwrap(), before);
    watch::unwatch(a.id());
}

#[test]
fn a_shrunk_file_cannot_invalidate_a_whole_folder_move() {
    let dir = Area::new();
    let session = Session { tabs: vec![dir.entry(1), dir.entry(2)], ..Default::default() };
    dir.seed(&session);
    let target = dir.0.join("new");
    fs::create_dir(&target).unwrap();
    for e in &session.tabs {
        let path = Path::new(e.path.as_ref().unwrap());
        fs::rename(path, target.join(path.file_name().unwrap())).unwrap();
    }
    fs::write(target.join("tab-1.txt"), b"a").unwrap();
    let mut store = Store::at(dir.0.clone()).unwrap();
    counts(on_disk(&mut store, &request(&dir.0, &target)), 2, 0);
    let next = store.load().session;
    assert_eq!(next.tabs[0].caret, 1);
    assert_eq!(next.tabs[0].anchor, 1);
    assert!(next.tabs[0].confirm_original);
    assert_eq!(next.tabs[1].caret, session.tabs[1].caret);
}

#[test]
fn unattended_probes_never_follow_a_link_installed_after_a_move() {
    use crate::files;
    let dir = Area::new();
    let first = dir.0.join("real");
    let second = dir.0.join("another");
    let link = dir.0.join("link");
    fs::create_dir(&first).unwrap();
    fs::create_dir(&second).unwrap();
    let path = first.join("file");
    fs::write(&path, b"first").unwrap();
    let original = Stamp::probe(&path, true).unwrap();
    fs::rename(&first, &link).unwrap();
    fs::write(second.join("file"), b"other").unwrap();
    files::tests::junction(&first, &second);
    assert!(Stamp::probe(&path, true).is_err());
    assert!(files::must_encrypt(Some(original), Some(&path), true).is_err());
    assert!(files::open_scoped(&path, std::sync::Arc::new(|| {}), true).is_err());
    fs::remove_dir(&first).unwrap();
    assert_eq!(fs::read(link.join("file")).unwrap(), b"first");
    assert_eq!(fs::read(second.join("file")).unwrap(), b"other");
}

#[test]
fn cold_updates_require_the_lock_and_keep_the_other_generation() {
    let dir = Area::new();
    let mut entry = dir.entry(1);
    let old = PathBuf::from(entry.path.as_ref().unwrap());
    let new = dir.0.join("dest");
    let mut fake: Stamp = entry.stamp.unwrap().into();
    other_volume(&mut fake);
    entry.stamp = Some(fake.into());
    let session = Session { tabs: vec![entry], ..Default::default() };
    dir.seed(&session);
    fs::rename(&old, &new).unwrap();
    let mut store = Store::at(dir.0.clone()).unwrap();
    assert!(Store::at(dir.0.clone()).is_err());
    counts(on_disk(&mut store, &request(&old, &new)), 1, 0);
    let updated = store.load().session;
    let tab = &updated.tabs[0];
    assert_eq!(tab.path.as_deref(), new.to_str());
    assert!(tab.confirm_original && tab.local_only);
    assert_eq!(tab.caret, session.tabs[0].caret);
    assert_eq!(tab.stamp, Some(Stamp::of_path(&new).unwrap().into()));
    let both = store.generations().unwrap();
    assert!(both.contains(&session) && both.contains(&updated));
    counts(on_disk(&mut store, &request(&old, &new)), 0, 0);
}
