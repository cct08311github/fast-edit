use super::*;
use crate::app::Ask;
use crate::edit::Cmd;
use crate::instance::{request as numbered, Listener};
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
    run_posted(a, |a| a.tab().buf.state == State::Ready && a.tab().buf.wanted().is_none());
    assert_eq!(a.tab().buf.path.as_deref(), Some(path));
}

fn plan(a: &App, req: &Moved) -> Vec<Checked> {
    let mut pins = Vec::new();
    check(req, rows(a).unwrap(), Instant::now() + WAIT, &mut pins).unwrap()
}

fn run(a: &mut App, req: Moved) -> Answer {
    let worker = std::thread::spawn(move || Listener.take(numbered(Action::Moved(req)), std::process::id()));
    run_posted(a, |_| worker.is_finished());
    worker.join().unwrap()
}

#[test]
fn a_late_answer_from_the_window_is_not_reported_as_nothing_done() {
    use std::sync::mpsc::RecvTimeoutError::{Disconnected, Timeout};
    for why in [Timeout, Disconnected] {
        assert_eq!(unanswered(why, APPLYING).code, Code::NO_ANSWER);
    }
    assert_eq!(unanswered(Timeout, REACHED).code, Code::NO_ANSWER);
    for (why, reached) in [(Timeout, QUEUED), (Disconnected, QUEUED), (Disconnected, REACHED)] {
        assert_eq!(unanswered(why, reached).code, Code::BUSY);
    }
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
    // FILETIME uses 100 ns ticks. Even sub-second rounding on a new
    // volume is not proof that the original bytes are still there.
    for ticks in [1, 10_000_000, 30_000_000] {
        assert!(!test(s, Stamp { modified: s.modified + ticks, ..cross }));
    }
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
fn a_move_holds_the_target_and_ancestors_without_blocking_other_saves() -> std::io::Result<()> {
    let area = Area::new();
    let top = area.0.join("top");
    let dir = top.join("folder");
    fs::create_dir_all(&dir)?;
    let (old, new) = (dir.join("old"), dir.join("new"));
    let (tmp, other) = (dir.join("temp"), dir.join("other"));
    fs::write(&old, b"moved")?;
    fs::write(&tmp, b"saved")?;
    fs::write(&other, b"prior")?;
    let row = Row {
        id: 1, token: 1, name: old.to_str().unwrap().to_owned(), stamp: Some(Stamp::of_path(&old)?),
    };
    fs::rename(&old, &new)?;
    let mut pins = Vec::new();
    let checked = check(&request(&old, &new), vec![row], Instant::now() + WAIT, &mut pins).unwrap();
    assert!(checked[0].target.is_some());
    assert_eq!(pins.len(), 1);
    fs::rename(&tmp, &other)?;
    assert_eq!(fs::read(&other)?, b"saved");
    assert!(fs::rename(&new, &old).is_err());
    assert!(fs::OpenOptions::new().write(true).open(&new).is_err());
    assert!(fs::rename(&dir, top.join("changed")).is_err());
    assert!(fs::rename(&top, area.0.join("moved")).is_err());
    assert_eq!(fs::read(&new)?, b"moved");
    drop(pins);
    fs::rename(&new, &old)?;
    fs::rename(&dir, top.join("changed"))?;
    fs::rename(&top, area.0.join("moved"))
}

#[test]
fn a_swap_or_a_shared_identity_cannot_displace_another_tab() {
    let stamp = |n| Stamp { id: (1, n as u64), identity: Some((1, [n; 16])), len: 4, modified: 8, encrypted: false };
    let row = |id, name: &str, n| Row { id, token: 1, name: name.into(), stamp: Some(stamp(n)) };
    let target = |path: &str, n| Target { path: path.into(), stamp: stamp(n), cross: false, changed: false };
    let a = row(1, r"C:\a", 1);
    let b = row(2, r"C:\b", 2);
    let mut taken = Taken::default();
    for entry in [&a, &b] {
        taken.add(entry.id, Some(&entry.name), entry.stamp);
    }
    assert!(!taken.reserve(&a, &target(&b.name, 1), false));
    assert!(!taken.reserve(&b, &target(&a.name, 2), false));
    taken.add(3, Some(r"C:\alias"), a.stamp);
    assert!(!taken.reserve(&a, &target(r"C:\new", 1), false));
    assert!(taken.reserve(&b, &target(r"C:\new", 2), false));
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
fn an_unusable_descendant_counts_as_kept_without_changing_the_tab() {
    let _one = posted_alone();
    let d = Area::new();
    let (old, new) = (d.0.join("a"), d.0.join("b"));
    fs::create_dir(&old).unwrap();
    fs::create_dir(&new).unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    // No file system lookup can make a trailing dot safe to rebase.
    let special = PathBuf::from(format!(r"\\?\{}\item.", old.display()));
    a.tab_mut().buf.path = Some(special.clone());
    a.push(Cmd::Insert("unsaved".into(), EditKind::Typing));
    let before = a.tab().buf.doc.snapshot().clone();
    let active = a.id();
    counts(run(&mut a, request(&old, &new)), 0, 1);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&special));
    assert!(a.tab().buf.doc.snapshot().same_as(&before));
    let regular = old.join("regular");
    fs::write(&regular, b"example").unwrap();
    opened(&mut a, &regular);
    let current = a.id();
    let moved = new.join("regular");
    fs::rename(&regular, &moved).unwrap();
    counts(run(&mut a, request(&old, &new)), 1, 1);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&moved));
    a.activate(active);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&special));
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().same_as(&before));
    a.push(Cmd::Undo);
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().is_empty());
    a.push(Cmd::Redo);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().same_as(&before));
    assert_eq!(fs::read(moved).unwrap(), b"example");
    watch::unwatch(current);
}

#[test]
fn an_unrepresentable_name_stays_under_the_original_folder() {
    use std::os::windows::ffi::OsStringExt;
    let _one = posted_alone();
    let d = Area::new();
    let (old, new) = (d.0.join("a"), d.0.join("b"));
    fs::create_dir(&new).unwrap();
    let other = new.join("a�b");
    fs::write(&other, b"different").unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let path = old.join(std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]));
    a.tab_mut().buf.path = Some(path.clone());
    // Even with matching IDs never let a lossy spelling choose the target.
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&other).unwrap());
    a.push(Cmd::Insert("pending".into(), EditKind::Typing));
    let before = a.tab().buf.doc.snapshot().clone();
    counts(run(&mut a, request(&old, &new)), 0, 1);
    counts(run(&mut a, request(&old.join("a�b"), &other)), 0, 0);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().same_as(&before));
    assert_eq!(fs::read(other).unwrap(), b"different");
}

#[test]
fn an_unpaired_surrogate_does_not_reserve_a_real_replacement_character() {
    use std::os::windows::ffi::OsStringExt;
    let _one = posted_alone();
    let d = Area::new();
    let from = d.0.join("old");
    let to = d.0.join("a�b");
    let other = d.0.join("other");
    fs::write(&from, b"document").unwrap();
    fs::write(&other, b"different").unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    opened(&mut a, &from);
    let tab = a.id();
    fs::rename(&from, &to).unwrap();
    let invalid = d.0.join(std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]));
    assert!(invalid.to_str().is_none());
    assert_eq!(invalid.to_string_lossy(), to.to_string_lossy());
    let second = a.add_tab();
    a.activate(second);
    assert_eq!(a.id(), second);
    a.tab_mut().buf.path = Some(invalid.clone());
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&to).unwrap());
    counts(run(&mut a, request(&from, &to)), 0, 1);
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&other).unwrap());
    counts(run(&mut a, request(&from, &to)), 1, 0);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&invalid));
    a.activate(tab);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&to));
    assert_eq!(fs::read(&to).unwrap(), b"document");
    assert_eq!(fs::read(&other).unwrap(), b"different");
    watch::unwatch(tab);
}

#[test]
fn every_held_name_counts_but_each_busy_tab_is_kept_only_once() {
    let _one = posted_alone();
    let d = Area::new();
    let (from, to) = (d.0.join("old"), d.0.join("new"));
    let owned = from.join("edit").join("mine");
    let incoming = from.join("open").join("another");
    let writing = from.join("save").join("chosen");
    let mut a = App::new(Default::default(), 96.0).unwrap();
    a.push(Cmd::Insert("unsaved".into(), EditKind::Typing));
    let before = a.tab().buf.doc.snapshot().clone();
    // Give a tempting target the same ID as the current file. No
    // pending path is entitled to borrow that ID or even pin the target.
    let target = to.join("moved");
    fs::create_dir(&to).unwrap();
    fs::write(&target, b"other").unwrap();
    let b = &mut a.tab_mut().buf;
    b.stamp = Some(Stamp::of_path(&target).unwrap());
    b.path = Some(owned.clone());
    b.pretend_opening(incoming.clone(), false);
    b.pretend_writing(Some(writing.clone()));
    for path in [owned.as_path(), &incoming, &writing, &from, incoming.parent().unwrap(), writing.parent().unwrap()] {
        let mut pins = Vec::new();
        let checked = check(&request(path, &target), rows(&a).unwrap(), Instant::now() + WAIT, &mut pins).unwrap();
        assert!(pins.is_empty());
        assert_eq!(checked.len(), 1);
        assert!(checked[0].target.is_none());
        a.tab_mut().buf.message.clear();
        counts(apply(&mut a, checked), 0, 1);
        let t = a.tab();
        assert!(t.buf.message.contains("已保留原路徑"));
        assert!(t.buf.doc.dirty() && t.buf.doc.snapshot().same_as(&before));
        assert_eq!(t.buf.held_paths().collect::<Vec<_>>(), [&owned, &incoming, &writing]);
    }
    counts(run(&mut a, request(&d.0.join("older"), &to)), 0, 0);
    let late = plan(&a, &request(&writing, &target));
    let saved = plan(&a, &request(&writing, &target));
    let b = &mut a.tab_mut().buf;
    b.pretend_idle();
    b.pretend_arrived();
    b.message = "ready".into();
    counts(apply(&mut a, late), 0, 1);
    assert_eq!(a.tab().buf.message, "ready");
    counts(run(&mut a, request(&writing, &target)), 0, 0);
    assert_eq!(a.tab().buf.path.as_ref(), Some(&owned));
    let b = &mut a.tab_mut().buf;
    b.path = Some(writing.clone());
    b.message = "已存檔".into();
    counts(apply(&mut a, saved), 0, 1);
    assert_eq!(a.tab().buf.message, "已存檔");
    assert_eq!(a.tab().buf.path.as_ref(), Some(&writing));
    a.push(Cmd::Undo);
    assert!(!a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().is_empty());
    a.push(Cmd::Redo);
    assert!(a.tab().buf.doc.dirty() && a.tab().buf.doc.snapshot().same_as(&before));
    assert_eq!(fs::read(&target).unwrap(), b"other");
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
    let stale = plan(&a, &req);
    assert!(stale[0].target.is_some());
    let original = a.tab().buf.stamp.unwrap();
    let replacement = Stamp { modified: original.modified ^ 1, ..original };
    let b = &mut a.tab_mut().buf;
    b.stamp = Some(replacement);
    b.message = "已重新核對".into();
    counts(apply(&mut a, stale), 0, 1);
    assert_eq!(a.tab().buf.message, "已重新核對");
    assert_eq!(a.tab().buf.stamp, Some(replacement));
    assert_eq!(a.tab().buf.path.as_ref(), Some(&old));
    a.tab_mut().buf.stamp = Some(original);
    let ready = plan(&a, &req);
    assert!(ready[0].target.is_some());
    a.tab_mut().buf.pretend_writing(None);
    counts(apply(&mut a, ready), 0, 1);
    let busy = plan(&a, &req);
    a.tab_mut().buf.pretend_idle();
    counts(apply(&mut a, busy), 0, 1);
    let ready = plan(&a, &req);
    a.add_tab();
    a.tabs[1].buf.pretend_writing(Some(new.clone()));
    counts(apply(&mut a, ready), 0, 1);
    a.tabs[1].buf.pretend_idle();
    a.tabs[1].buf.path = Some(dir.0.join("alias"));
    a.tabs[1].buf.stamp = a.tabs[0].buf.stamp;
    counts(run(&mut a, req), 0, 1);
    assert_eq!(a.tabs[0].buf.path.as_ref(), Some(&old));
    watch::unwatch(a.id());
}

#[test]
fn a_move_with_changed_content_keeps_saying_so() {
    let _one = posted_alone();
    let dir = Area::new();
    let (old, new) = (dir.0.join("before"), dir.0.join("after"));
    fs::write(&old, b"base").unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    opened(&mut a, &old);
    fs::rename(&old, &new).unwrap();
    fs::write(&new, b"longer text").unwrap();
    counts(run(&mut a, request(&old, &new)), 1, 0);
    assert_eq!(a.tab().buf.external, Some("檔案已被其他程式修改"));
    assert!(a.tab().buf.confirm_original && !a.tab().buf.doc.dirty());
    // A later move that changes nothing does not make what is shown current.
    a.tab_mut().buf.external = Some("檔案已被移除或改名");
    let again = dir.0.join("again");
    fs::rename(&new, &again).unwrap();
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&again).unwrap());
    counts(run(&mut a, request(&new, &again)), 1, 0);
    assert_eq!(a.tab().buf.external, Some("檔案已被其他程式修改"));
    // Reading it again does, and such a move then has nothing to report.
    a.open(a.id(), again.clone(), true);
    window::run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == State::Ready);
    assert_eq!((a.tab().buf.external, a.tab().buf.stale), (None, false));
    a.tab_mut().buf.external = Some("檔案已被移除或改名");
    let last = dir.0.join("last");
    fs::rename(&again, &last).unwrap();
    a.tab_mut().buf.stamp = Some(Stamp::of_path(&last).unwrap());
    counts(run(&mut a, request(&again, &last)), 1, 0);
    assert_eq!(a.tab().buf.external, None);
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
        assert!(a.tab().buf.comparing() && a.tab().buf.confirm_original);
        a.save(a.id(), None, false);
        assert!(a.tab().buf.writing() && a.modals.is_empty());
        assert_eq!(fs::read(&new).unwrap(), target);
        if typing {
            a.push(Cmd::Insert("y".into(), EditKind::Single));
        }
        run_posted(&mut a, |a| !a.tab().buf.writing());
        assert!(!a.tab().buf.comparing());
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
    assert!(!a.tab().buf.comparing() && a.tab().buf.confirm_original);
    a.save(a.id(), Some(alias.clone()), false);
    run_posted(&mut a, |a| !a.tab().buf.writing());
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
        assert_eq!(compare::same(&snap, &file, stamp, &AtomicBool::new(false), None).unwrap(), same);
        assert!(!compare::same(&snap, &file, stamp, &AtomicBool::new(true), None).unwrap());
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
    assert!(a.tab().buf.comparing() && a.tab().buf.writing());
    a.tab_mut().buf.stamp.as_mut().unwrap().encrypted = true;
    run_posted(&mut a, |a| !a.tab().buf.comparing() && !a.tab().buf.writing());
    assert!(a.tab().buf.confirm_original && !a.tab().buf.writing());
    assert!(matches!(a.modals.front().map(|m| &m.ask), Some(Ask::SaveChanged(p)) if p.path == new));
    assert_eq!(fs::read(&new).unwrap(), before);
    watch::unwatch(a.id());
}

#[test]
fn a_live_move_of_a_shorter_dormant_file_round_trips_the_session() {
    let _one = posted_alone();
    let dir = Area::new();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let mut entry = dir.entry(1);
    let old = PathBuf::from(entry.path.as_ref().unwrap());
    let new = dir.0.join("moved");
    entry.top = entry.caret;
    a.tabs.push(Tab::dormant(&entry));
    fs::rename(&old, &new).unwrap();
    fs::write(&new, b"x").unwrap();
    counts(run(&mut a, request(&old, &new)), 1, 0);
    assert!(a.tabs[1].buf.parked.is_some());
    let saved = a.tabs[1].session_entry().unwrap().unwrap();
    let session = Session { tabs: vec![saved], ..Session::default() };
    dir.seed(&session);
    let mut store = Store::at(dir.0.clone()).unwrap();
    let loaded = store.load();
    assert!(loaded.warning.is_empty());
    assert_eq!(loaded.session.tabs.len(), 1);
    let t = &loaded.session.tabs[0];
    assert_eq!(t.path.as_deref(), new.to_str());
    assert!(t.local_only && t.confirm_original && t.backup.is_none());
    assert_eq!((t.top, t.caret, t.anchor), (1, 1, 1));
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

#[test]
fn only_a_certain_failure_counts_as_kept_after_a_cold_move() {
    use crate::files::interruption::{fail_at, Point};
    for point in [Point::BeforeRename, Point::Published] {
        let dir = Area::new();
        let entry = dir.entry(1);
        let old = PathBuf::from(entry.path.as_ref().unwrap());
        let new = dir.0.join("renamed");
        let session = Session {
            tabs: vec![entry],
            ..Default::default()
        };
        dir.seed(&session);
        fs::rename(&old, &new).unwrap();
        let mut store = Store::at(dir.0.clone()).unwrap();
        let reply = fail_at(point, 64, || on_disk(&mut store, &request(&old, &new)));
        if point == Point::Published {
            assert_eq!(reply.code, Code::NO_ANSWER);
            assert!(!reply.result.contains_key("kept") && !reply.result.contains_key("followed"));
            assert_eq!(store.load().session.tabs[0].path.as_deref(), new.to_str());
            assert!(store.generations().unwrap().contains(&session));
        } else {
            counts(reply, 0, 1);
            assert_eq!(store.load().session, session);
        }
    }
}

#[test]
fn a_move_cannot_escape_the_shared_queue_or_leave_a_stranded_callback() {
    let _one = posted_alone();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let req = || request(Path::new(r"C:\before"), Path::new(r"C:\after"));
    let pending = queue(req(), Instant::now() + Duration::from_millis(60)).unwrap();
    let bytes = req().from.path.len() + req().to.path.len();
    assert_eq!(Listener::queue_usage(), (1, 2, bytes, 0));
    assert_eq!(pending.wait().code, Code::BUSY);
    for _ in 0..65 {
        assert_eq!(live(req(), Instant::now() + WAIT).code, Code::BUSY);
    }
    assert_eq!(Listener::queue_usage(), (1, 2, bytes, 0));
    run_posted(&mut a, |_| !ACTIVE.load(Ordering::Acquire));
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
    counts(run(&mut a, req()), 0, 0);
}

#[test]
fn the_second_callback_still_owns_the_move_after_the_worker_has_withdrawn() {
    let _one = posted_alone();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let req = || request(Path::new(r"C:\before"), Path::new(r"C:\after"));
    let pending = queue(req(), Instant::now() + Duration::from_secs(1)).unwrap();
    // The marker is queued before the first callback can start the
    // worker. Run just that callback and let the worker withdraw.
    let (sent, seen) = mpsc::channel();
    window::post(move |_| sent.send(()).unwrap());
    run_posted(&mut a, |_| seen.try_recv().is_ok());
    assert_eq!(pending.rx.recv_timeout(WAIT), Err(mpsc::RecvTimeoutError::Disconnected));
    let bytes = req().from.path.len() + req().to.path.len();
    assert_eq!(Listener::queue_usage(), (1, 2, bytes, 0));
    assert_eq!(live(req(), Instant::now() + WAIT).code, Code::BUSY);
    run_posted(&mut a, |_| !ACTIVE.load(Ordering::Acquire));
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
    counts(run(&mut a, req()), 0, 0);
}

#[test]
fn a_move_releases_its_slot_on_early_exit_and_checks_the_window_again_at_commit() {
    let _one = posted_alone();
    let dir = Area::new();
    let (old, new) = (dir.0.join("before"), dir.0.join("after"));
    fs::write(&old, b"before").unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    opened(&mut a, &old);
    fs::rename(&old, &new).unwrap();
    let req = || request(&old, &new);
    let start = || queue(req(), Instant::now() + WAIT).unwrap();
    let gone = |_: &App| !ACTIVE.load(Ordering::Acquire);
    let freed = || assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));

    let pending = start();
    crate::resources::starved(|| run_posted(&mut a, gone));
    assert_eq!(pending.wait().code, Code::BUSY);
    freed();
    a.tab_mut().buf.path = Some(PathBuf::from("x".repeat(MAX_BYTES + 1)));
    let pending = start();
    run_posted(&mut a, gone);
    assert_eq!(pending.wait().code, Code::BUSY);
    freed();
    a.tab_mut().buf.path = Some(old.clone());

    // The queue marker is already ahead of the second callback. Make
    // the window unavailable after the inventory but before the commit.
    let pending = start();
    let (sent, seen) = mpsc::channel();
    window::post(move |_| sent.send(()).unwrap());
    run_posted(&mut a, |_| seen.try_recv().is_ok());
    a.quit = true;
    run_posted(&mut a, gone);
    assert_eq!(pending.wait().code, Code::BUSY);
    freed();
    assert_eq!(a.tab().buf.path.as_deref(), Some(old.as_path()));
    assert!(fs::OpenOptions::new().write(true).open(&new).is_ok());
    a.quit = false;
    counts(run(&mut a, req()), 1, 0);
    assert_eq!(a.tab().buf.path.as_deref(), Some(new.as_path()));
    watch::unwatch(a.id());
    freed();
}

#[test]
fn replacing_the_document_retires_its_comparison_and_waiting_save() {
    let _one = posted_alone();
    let dir = Area::new();
    let path = dir.0.join("text");
    fs::write(&path, b"saved").unwrap();
    let mut a = App::new(Default::default(), 96.0).unwrap();
    opened(&mut a, &path);
    a.push(Cmd::Insert("x".into(), EditKind::Single));
    let stamp = Stamp::of_path(&path).unwrap();
    let token = a.tab().buf.token;
    let retired = Arc::downgrade(&a.tab().buf.cancel);
    compare::begin(a.tab_mut(), path.clone(), stamp);
    assert!(a.tab().buf.comparing());
    a.save(a.id(), None, false);
    assert!(a.tab().buf.writing() && a.tab().buf.saving_to().is_some());
    let source = Source::from_bytes(b"other".to_vec(), Enc::Utf8);
    let document = fastedit_core::Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
    a.tab_mut().reset(document, source);
    let b = &a.tab().buf;
    assert_ne!(b.token, token);
    assert!(!b.comparing() && !b.writing() && b.saving_to().is_none());
    // The comparison holds the retired cancellation flag through its
    // final file check and the posting of the reply. Drain that reply too.
    run_posted(&mut a, |_| retired.upgrade().is_none());
    let (sent, seen) = mpsc::channel();
    window::post(move |_| sent.send(()).unwrap());
    run_posted(&mut a, |_| seen.try_recv().is_ok());
    a.receive(a.id(), crate::tab::Version::Content(token), |_, _| panic!("a replaced document received a stale result"));
    assert!(a.modals.is_empty());
    assert_eq!(fs::read(&path).unwrap(), b"saved");
    watch::unwatch(a.id());
}

#[test]
fn an_expired_move_does_not_open_a_store_or_queue_an_update() {
    let _one = posted_alone();
    let req = || request(Path::new(r"C:\before"), Path::new(r"C:\after"));
    let before = crate::files::APP_DATA_LOOKUPS.get();
    let serving = AtomicBool::default();
    let now = Instant::now();
    assert_eq!(cold(req(), now, &serving).code, Code::BUSY);
    assert!(!serving.load(Ordering::SeqCst));
    assert_eq!(crate::files::APP_DATA_LOOKUPS.get(), before);
    assert_eq!(live(req(), now).code, Code::BUSY);
    assert!(!ACTIVE.load(Ordering::Acquire));
    assert_eq!(crate::files::APP_DATA_LOOKUPS.get(), before);
}

#[test]
fn the_cold_writer_must_claim_the_deadline_before_changing_any_generation() {
    let dir = Area::new();
    let entry = dir.entry(1);
    let old = PathBuf::from(entry.path.as_ref().unwrap());
    let new = dir.0.join("renamed");
    let session = Session {
        tabs: vec![entry],
        ..Default::default()
    };
    dir.seed(&session);
    fs::rename(&old, &new).unwrap();
    let mut store = Store::at(dir.0.clone()).unwrap();
    // A fresh lease has not yet observed the generation written by seed.
    assert!(store.generations().is_err());
    let initial = store.load();
    assert!(initial.warning.is_empty());
    assert_eq!(initial.session, session);
    let before = store.generations().unwrap();
    let req = request(&old, &new);
    let timed_out = AtomicBool::new(true);
    assert_eq!(
        on_disk_until(&mut store, &req, Instant::now() + WAIT, &timed_out).code,
        Code::BUSY
    );
    assert_eq!(store.generations().unwrap(), before);
    let serving = AtomicBool::default();
    assert_eq!(
        on_disk_until(&mut store, &req, Instant::now(), &serving).code,
        Code::BUSY
    );
    assert_eq!(store.generations().unwrap(), before);
    assert!(!serving.load(Ordering::SeqCst));
    counts(
        on_disk_until(&mut store, &req, Instant::now() + WAIT, &serving),
        1,
        0,
    );
    assert!(serving.load(Ordering::SeqCst));
    assert_eq!(store.load().session.tabs[0].path.as_deref(), new.to_str());
    assert!(store.generations().unwrap().contains(&session));
}
