use super::*;
use crate::edit::Cmd;
use crate::session::tests::Area;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Document, EditKind, Enc, Source};
use std::cell::Cell;
use std::fs::File;
use windows::Win32::Foundation::HWND;

thread_local! {
    pub(super) static REPLY: Cell<Option<Answer>> = const { Cell::new(None) };
}

const TEXT: &[u8] = b"abc\r\n\xe9xyz\r\n";

fn app() -> App {
    App::new(HWND::default(), 96.0).unwrap()
}

/// Only synthetic data under target/. An extension that the shell would
/// recognise must not become executable or even appear on the command line.
fn fixture() -> (Area, App) {
    let area = Area::new();
    let path = area.0.join("範例 & 01.cmd");
    File::create_new(&path).unwrap().write_all(TEXT).unwrap();
    let mut a = app();
    let t = a.tab_mut();
    let enc = Enc::Windows1252;
    let source = Source::from_bytes(TEXT.to_vec(), enc);
    t.buf.doc = Document::new(Snapshot::from_source(source.clone(), enc));
    t.buf.source = source;
    t.buf.stamp = Some(Stamp::of_path(&path).unwrap());
    t.buf.path = Some(path);
    t.buf.read_only = true;
    t.buf.digest = crate::memory::fingerprint(&t.buf.source);
    (t.view.top, t.view.caret, t.view.anchor, t.view.x) = (5, 8, 6, 17.0);
    (area, a)
}

#[test]
fn only_the_current_executable_can_be_the_program_and_neither_path_nor_text_is_an_argument() {
    let (command, _pin) = own_command().unwrap();
    assert_eq!(command.get_program(), std::env::current_exe().unwrap());
    assert!(command.get_args().eq(["--new-window", "--from-tab"]));
}

#[test]
fn input_requires_a_single_verified_local_entry_without_drafts() {
    let (_area, a) = fixture();
    let origin = Origin::capture(a.tab()).unwrap();
    let mut bytes = origin.encode().unwrap();
    let request = decode(&bytes).unwrap();
    assert_eq!(request.entry, origin.entry);
    assert!(request.read_only);
    assert!(!bytes.windows(TEXT.len()).any(|b| b == TEXT));
    assert!((0..bytes.len()).all(|i| decode(&bytes[..i]).is_none()));
    bytes[1] = 1;
    assert!(decode(&bytes).is_none());
    bytes[0] = 2;
    bytes[1] = 0;
    assert!(decode(&bytes).is_none());
    assert!(decode(&vec![0; MAX_INPUT + 1]).is_none());

    let mut bad = Vec::new();
    let e = origin.entry.clone();
    for name in [r"\\host\share\a", "//host/share/a", r"\\?\C:\a", r"C:a", r"\a", "a", r"1:\a"] {
        assert!(local_name(&Entry { path: Some(name.into()), ..e.clone() }).is_none(), "{name}");
    }
    assert_eq!(local_name(&Entry { path: Some(r"d:\a".into()), ..e.clone() }), Some(Path::new(r"d:\a")));
    let predecessor = Entry { previous_backup: Some([6; 16]), ..e.clone() };
    assert!(Session { tabs: vec![predecessor], ..Default::default() }.encode().is_err());
    let mut journal = vec![0, 0];
    journal.extend(Session { tabs: vec![e.clone()], ..Default::default() }.encode_generation(1).unwrap());
    assert!(decode(&journal).is_none());
    for entry in [
        Entry { local_only: false, ..e.clone() },
        Entry { path: Some(r"\\host\share\sample.txt".into()), ..e.clone() },
        Entry { confirm_original: true, ..e.clone() },
        Entry { backup: Some([7; 16]), ..e.clone() },
        Entry { backup: Some([7; 16]), encrypt_next: true, confirm_original: true,
            stamp: Some(fastedit_core::session::FileState { encrypted: false, ..e.stamp.unwrap() }), ..e.clone() },
        Entry { backup: Some([7; 16]), previous_backup: Some([6; 16]), ..e.clone() },
        Entry { enc: None, ..e.clone() },
        Entry { stamp: Some(fastedit_core::session::FileState { identity: None, ..e.stamp.unwrap() }), ..e.clone() },
    ] {
        bad.push(Session { tabs: vec![entry], ..Default::default() });
    }
    let other = Entry { path: Some(r"C:\another.txt".into()), ..e.clone() };
    bad.push(Session { tabs: vec![e.clone(), other], ..Default::default() });
    bad.push(Session { tabs: vec![e.clone()], recent: vec![e.path.unwrap()], active: 0 });
    for record in bad {
        let mut bytes = vec![0, 0];
        bytes.extend(record.encode().unwrap());
        assert!(decode(&bytes).is_none());
    }
}

#[test]
fn both_streams_must_be_pipes_and_the_reply_is_only_a_fixed_marker() {
    let (area, a) = fixture();
    let origin = Origin::capture(a.tab()).unwrap();
    let bytes = origin.encode().unwrap();
    let disk = area.0.join("input.dat");
    File::create_new(&disk).unwrap().write_all(&bytes).unwrap();
    let feed = || {
        let (input, mut writer) = io::pipe().unwrap();
        writer.write_all(&bytes).unwrap();
        input
    };
    let (mut read, output) = io::pipe().unwrap();
    assert!(receive_from(File::open(&disk).unwrap(), &output).is_none());
    let plain = File::options().append(true).open(&disk).unwrap();
    assert!(receive_from(feed(), &plain).is_none());
    send_reply(plain, Answer::Ready);
    assert_eq!(std::fs::read(&disk).unwrap(), bytes);
    assert_eq!(receive_from(feed(), &output).unwrap().entry, origin.entry);
    send_reply(output, Answer::Ready);
    let mut data = Vec::new();
    read.read_to_end(&mut data).unwrap();
    assert_eq!(data, READY);
}

#[test]
fn a_spawn_empty_pipe_wrong_reply_or_timeout_cannot_confirm_a_move() {
    let cancel = AtomicBool::new(false);
    let (read, mut write) = io::pipe().unwrap();
    assert!(pipe(&read));
    assert_eq!(acknowledged(&read).unwrap(), None);
    assert_eq!(wait(&read, &cancel, Instant::now(), || Ok(true)).unwrap_err().kind(), io::ErrorKind::TimedOut);
    write.write_all(&READY).unwrap();
    assert!(wait(&read, &cancel, Instant::now() + WAIT, || Ok(false)).is_err());
    assert_eq!(wait(&read, &cancel, Instant::now() + WAIT, || Ok(true)).unwrap(), Answer::Ready);
    cancel.store(true, Ordering::Relaxed);
    assert!(wait(&read, &cancel, Instant::now() + WAIT, || Ok(true)).is_err());
    for bad in [b"F".as_slice(), b"FE0", b"FE1X", b"FE2X"] {
        let (read, mut write) = io::pipe().unwrap();
        write.write_all(bad).unwrap();
        assert!(acknowledged(&read).is_err());
    }
}

#[test]
fn a_loaded_but_changed_view_ends_the_wait_without_confirming_a_move() {
    let (read, output) = io::pipe().unwrap();
    send_reply(output, Answer::Retained);
    let cancel = AtomicBool::new(false);
    let mut checks = 0;
    let answer = wait(&read, &cancel, Instant::now() + WAIT, || {
        checks += 1;
        Ok(checks == 1)
    }).unwrap();
    assert_eq!(answer, Answer::Retained);
    assert_eq!(checks, 1);
    assert_eq!(acknowledged(&read).unwrap(), Some(Answer::Retained));
}

#[test]
fn an_expired_launch_stays_reserved_until_the_window_processes_the_result() {
    let _one = posted_alone();
    let (_area, mut a) = fixture();
    let id = a.id();
    let origin = Origin::capture(a.tab()).unwrap();
    assert!(!STARTING.swap(true, Ordering::AcqRel));
    let revision = a.tab().buf.doc.revision();
    a.tab_mut().view.queue.push_back(Cmd::Insert("late".into(), EditKind::Typing));
    Starting.deliver(id, origin, true, Instant::now(), Err(true));
    assert!(STARTING.load(Ordering::Acquire));
    run_posted(&mut a, |_| !STARTING.load(Ordering::Acquire));
    assert_eq!(a.id(), id);
    assert_eq!(a.tab().buf.message, TIMED_OUT);
    assert!(TIMED_OUT.contains("30 秒"));
    assert_eq!(a.tab().buf.doc.revision(), revision);
    assert!(matches!(a.tab().view.queue.front(), Some(Cmd::Insert(text, _)) if text == "late"));
    assert_eq!(a.tab().buf.doc.snapshot().read(0, TEXT.len() as u64, crate::view::UI).unwrap(), TEXT);
}

#[test]
fn a_child_without_a_window_is_ended() {
    let mut child = Command::new("cmd").args(["/c", "pause"]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    assert!(main_window(child.id()).is_none());
    assert!(stop(&mut child));
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn a_confirmation_requires_the_exact_saved_bytes_and_an_unchanged_path() {
    let (_area, a) = fixture();
    let t = a.tab();
    let origin = Origin::capture(t).unwrap();
    let snap = t.buf.doc.snapshot();
    let path = t.buf.path.as_ref().unwrap();
    let cancel = AtomicBool::new(false);
    // Another program holding the file open for writing is not in the way
    // of reading and comparing the bytes, and is not held off by it.
    let writer = File::options().write(true).open(path).unwrap();
    assert!(crate::instance::same_saved(snap, path, Stamp::of_path(path).unwrap(), &cancel, None).unwrap());
    // A deadline that has passed ends the reading.
    assert!(!crate::instance::same_saved(snap, path, Stamp::of_path(path).unwrap(), &cancel, Some(std::time::Instant::now())).unwrap());
    // The whole check also pins the file, which a writer in it refuses.
    assert!(origin.checked(snap, &cancel, None).is_err());
    drop(writer);
    origin.checked(snap, &cancel, None).unwrap();
    File::options().write(true).open(path).unwrap();
    let different = Snapshot::from_source(Source::from_bytes(vec![b'x'; TEXT.len()], snap.enc), snap.enc);
    assert!(origin.checked(&different, &cancel, None).is_err());
    assert!(!pipe(&File::open(path).unwrap()));
    let other = path.with_extension("txt");
    std::fs::rename(path, other).unwrap();
    File::create_new(path).unwrap().write_all(TEXT).unwrap();
    assert!(origin.checked(snap, &cancel, None).is_err());
}

#[test]
fn pinning_or_coloring_the_receiving_tab_keeps_the_original_open() {
    let _one = posted_alone();
    let (_area, parent) = fixture();
    let origin = Origin::capture(parent.tab()).unwrap();
    for pin in [true, false] {
        let mut child = app();
        REPLY.set(None);
        child.accept_window(decode(&origin.encode().unwrap()).unwrap());
        if pin {
            child.toggle_pin(child.id());
        } else {
            child.tab_mut().mark.color = 2;
        }
        let changed = child.tab().mark;
        assert_ne!(changed, origin.entry.mark);
        run_posted(&mut child, |a| a.tab().buf.wanted().is_none());
        assert_eq!(REPLY.get(), Some(Answer::Retained));
        assert_eq!(child.tab().mark, changed);
        assert!(child.window_request.is_none());
        assert_eq!(child.tab().buf.doc.snapshot().read(0, TEXT.len() as u64, fastedit_core::Access::Cached).unwrap(), TEXT);
        crate::watch::unwatch(child.id());
    }
}

#[test]
fn the_actual_scan_restores_encoding_selection_and_read_only_before_replying() {
    let _one = posted_alone();
    let (_area, parent) = fixture();
    let origin = Origin::capture(parent.tab()).unwrap();
    origin.checked(parent.tab().buf.doc.snapshot(), &AtomicBool::new(false), None).unwrap();
    let mut child = app();
    let request = decode(&origin.encode().unwrap()).unwrap();
    REPLY.set(None);
    child.accept_window(request);
    assert_eq!(REPLY.get(), None);
    run_posted(&mut child, |a| a.tab().buf.wanted().is_none());
    assert_eq!(REPLY.get(), Some(Answer::Ready));
    assert!(child.window_request.is_none());
    let t = child.tab();
    assert!(t.buf.local_only && t.buf.read_only);
    assert_eq!(t.buf.doc.snapshot().enc, Enc::Windows1252);
    assert_eq!((t.view.top, t.view.caret, t.view.anchor, t.view.x), (5, 8, 6, 17.0));
    assert_eq!(t.buf.doc.snapshot().read(0, TEXT.len() as u64, fastedit_core::Access::Cached).unwrap(), TEXT);
    REPLY.set(None);
    child.window_loaded(0);
    assert_eq!(REPLY.get(), None);
    crate::watch::unwatch(child.id());
}

#[test]
fn a_changed_file_is_never_acknowledged() {
    let _one = posted_alone();
    let (_area, parent) = fixture();
    let origin = Origin::capture(parent.tab()).unwrap();
    let mut child = app();
    let request = decode(&origin.encode().unwrap()).unwrap();
    std::fs::write(parent.tab().buf.path.as_ref().unwrap(), b"changed after the request").unwrap();
    assert!(pinned(&request.entry).is_err());
    REPLY.set(None);
    child.accept_window(request);
    run_posted(&mut child, |a| a.tab().buf.wanted().is_none());
    assert_eq!(REPLY.get(), Some(Answer::Retained));
    assert!(child.window_request.is_none());
    assert!(child.tab().buf.parked.is_some());
}

#[test]
fn rejecting_a_request_or_failing_to_start_or_finish_a_scan_retains_the_original_once() {
    let _one = posted_alone();
    let (_area, parent) = fixture();
    let original = Origin::capture(parent.tab()).unwrap().encode().unwrap();
    for reason in 0..4 {
        let mut child = app();
        let mut request = decode(&original).unwrap();
        REPLY.set(None);
        match reason {
            0 => {
                child.new_tab();
                child.accept_window(request);
            }
            1 => crate::resources::starved(|| child.accept_window(request)),
            2 => {
                request.tab = child.id();
                child.window_request = Some(request);
                child.scanned(0, crate::files::Scan::Failed, None);
            }
            _ => {
                request.tab = child.id();
                child.window_request = Some(request);
                child.close_tab(child.id());
            }
        }
        assert_eq!(REPLY.take(), Some(Answer::Retained), "reason {reason}");
        assert!(child.window_request.is_none());
        child.window_loaded(0);
        assert!(REPLY.get().is_none());
    }
}

#[test]
fn an_acknowledged_open_survives_navigation_but_a_move_or_different_document_does_not() {
    for (moving, replace) in [(false, false), (false, true), (true, false)] {
        let (_area, mut a) = fixture();
        let id = a.id();
        let origin = Origin::capture(a.tab()).unwrap();
        let t = a.tab_mut();
        (t.view.top, t.view.caret, t.view.anchor, t.view.x) = (0, 2, 1, 0.0);
        t.buf.location_ticket += 1;
        if replace {
            t.buf.token += 1;
        }
        a.finish_window(0, origin, moving, true);
        assert_eq!(a.id(), id);
        assert_eq!(a.tab().buf.message, if moving || replace { UNCERTAIN } else { "已在新視窗開啟" });
    }
}

#[test]
fn neither_a_ready_pipe_nor_a_second_try_extends_the_launch_deadline() {
    assert_eq!(WAIT, Duration::from_secs(30));
    let (input, output) = io::pipe().unwrap();
    send_reply(output, Answer::Ready);
    for cancelled in [true, false] {
        let until = if cancelled { Instant::now() + WAIT } else { Instant::now() };
        assert_eq!(wait(&input, &AtomicBool::new(cancelled), until, || panic!()).unwrap_err().kind(), io::ErrorKind::TimedOut);
    }
    assert_eq!(acknowledged(&input).unwrap(), Some(Answer::Ready));
}

#[test]
fn a_successful_scan_with_a_different_bom_or_adjusted_caret_cannot_close_the_original() {
    let _one = posted_alone();
    let (_area, parent) = fixture();
    let origin = Origin::capture(parent.tab()).unwrap();
    for bom in [true, false] {
        let mut request = decode(&origin.encode().unwrap()).unwrap();
        if bom {
            request.start = 3;
        } else {
            // This offset splits a CRLF and must move during restoration.
            request.entry.caret = 4;
        }
        let mut child = app();
        REPLY.set(None);
        child.accept_window(request);
        run_posted(&mut child, |a| a.tab().buf.wanted().is_none());
        assert!(child.tab().buf.state == State::Ready);
        assert!(child.window_request.is_none());
        assert_eq!(REPLY.get(), Some(Answer::Retained));
        REPLY.set(None);
        child.window_loaded(0);
        assert_eq!(REPLY.get(), None);
        crate::watch::unwatch(child.id());
    }
}

#[test]
fn only_a_confirmed_move_can_close_and_background_edits_always_win() {
    let (_area, mut a) = fixture();
    let id = a.id();
    let before = || Origin::capture(a.tab()).unwrap();
    let (open, uncertain, transfer) = (before(), before(), before());
    a.finish_window(0, open, false, true);
    assert_eq!(a.id(), id);
    a.finish_window(0, uncertain, true, false);
    assert_eq!(a.id(), id);
    a.new_tab();
    let home = a.id();
    a.finish_window(0, transfer, true, true);
    assert!(a.at(id).is_none());
    assert_eq!(a.id(), home);

    for change in 0..17 {
        let (_area, mut a) = fixture();
        let id = a.id();
        let transfer = Origin::capture(a.tab()).unwrap();
        let t = a.tab_mut();
        match change {
            0 => t.buf.doc.edit(0, 0, b"new", 0, EditKind::Single),
            1 => t.view.comp = Some((vec![0x4e00], 1)),
            2 => t.view.queue.push_back(Cmd::Insert("待輸入".into(), EditKind::Single)),
            3 => t.buf.pretend_writing(None),
            4 => t.buf.stamp.as_mut().unwrap().modified ^= 1,
            5 => t.buf.path = Some(t.buf.path.as_ref().unwrap().with_extension("new")),
            6 => t.buf.token += 1,
            7 => t.buf.opening += 1,
            8 => t.buf.read_only = false,
            9 => t.buf.locked = true,
            10 => t.buf.temporary = true,
            11 => t.buf.external = Some("已變更"),
            12 => t.view.caret += 1,
            13 => t.buf.copy_asked = true,
            14 => t.buf.location_ticket += 1,
            15 => t.buf.local_only = !t.buf.local_only,
            _ => t.buf.pretend_comparing(),
        }
        a.finish_window(0, transfer, true, true);
        assert_eq!(a.id(), id, "change {change}");
        assert_eq!(a.tab().buf.message, UNCERTAIN);
    }
}

#[test]
fn never_launch_for_a_draft_or_temporary_or_unknown_file() {
    assert!(Origin::capture(&Tab::new()).is_none());
    let (_area, mut a) = fixture();
    let t = a.tab_mut();
    t.buf.temporary = true;
    assert!(Origin::capture(t).is_none());
    t.buf.temporary = false;
    t.buf.path = Some(r"\\host\share\doc.txt".into());
    assert!(Origin::capture(t).is_none());
    t.buf.path = Some(r"C:\work\doc.txt".into());
    t.buf.doc.unsaved();
    assert!(Origin::capture(t).is_none());
    t.buf.path = None;
    t.buf.stamp = None;
    a.separate_window(true);
    assert_eq!(a.tab().buf.message, if cfg!(feature = "bench") { BENCH } else { SAVE_FIRST });
}

#[test]
fn a_bom_and_a_large_read_only_file_are_acknowledged_after_indexing() {
    let _one = posted_alone();
    let area = Area::new();
    for (name, head, start, enc, state) in [
        ("short.txt", b"\xff\xfea\0", 2, Enc::Utf16Le, State::Ready),
        ("large.txt", b"\xef\xbb\xbfa", 3, Enc::Utf8, State::ReadOnly),
    ] {
        let path = area.0.join(name);
        let mut file = File::create_new(&path).unwrap();
        file.write_all(head).unwrap();
        if state == State::ReadOnly {
            file.set_len(SMALL_FILE + 1).unwrap();
        }
        drop(file);
        let mut parent = app();
        parent.open_file(path);
        run_posted(&mut parent, |a| {
            let b = &a.tab().buf;
            b.wanted().is_none() && b.path.is_some() && b.state == state && b.doc.snapshot().newlines().is_some()
        });
        let origin = Origin::capture(parent.tab()).unwrap();
        assert_eq!((origin.start, origin.entry.enc), (start, Some(enc)));
        let mut child = app();
        REPLY.set(None);
        child.accept_window(decode(&origin.encode().unwrap()).unwrap());
        assert_eq!(REPLY.get(), None);
        run_posted(&mut child, |a| a.window_request.is_none());
        assert_eq!(REPLY.get(), Some(Answer::Ready));
        let t = child.tab();
        assert_eq!(t.buf.state, state);
        assert!(t.buf.doc.snapshot().newlines().is_some());
        assert_eq!((t.buf.start, t.view.caret, t.view.anchor), (start, start, start));
        assert_eq!(t.buf.source.in_memory(), state == State::Ready);
        REPLY.set(None);
        crate::watch::unwatch(parent.id());
        crate::watch::unwatch(child.id());
    }
}

#[test]
fn reentry_does_not_release_another_launch_and_a_failed_start_releases_its_own() {
    let _one = posted_alone();
    let (_area, mut a) = fixture();
    let id = a.id();
    assert!(Origin::capture(a.tab()).is_some());
    crate::resources::starved(|| {
        assert!(!STARTING.swap(true, Ordering::AcqRel));
        let first = Starting;
        a.separate_window(true);
        assert!(STARTING.load(Ordering::Acquire));
        assert_eq!(a.tab().buf.message, if cfg!(feature = "bench") { BENCH } else { "正在等候新視窗，請稍後再試。" });
        drop(first);
        for moving in [false, true] {
            a.separate_window(moving);
            assert!(!STARTING.load(Ordering::Acquire));
            assert_eq!(a.tab().buf.message, if cfg!(feature = "bench") { BENCH } else { FAILED });
            assert_eq!((a.tabs.len(), a.id()), (1, id));
        }
    });
}
