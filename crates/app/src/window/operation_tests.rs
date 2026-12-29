use super::*;
use std::sync::Arc;

/// A real EDIT control on a window owned by this test thread.
fn with_find(check: impl FnOnce(HWND, HWND)) {
    let _one = posted_alone();
    let (h, _window) = crate::gfx::owned_test_window(800, 600);
    // SAFETY: the parent owns this child until _window is dropped.
    let edit = unsafe {
        CreateWindowExW(
            Default::default(),
            w!("EDIT"),
            None,
            WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
            0,
            0,
            1,
            1,
            Some(h),
            None,
            None,
            None,
        )
        .unwrap()
    };
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            FIND.set(HWND::default());
            LAST_FIND.take();
            drop(APP.take());
        }
    }
    let _reset = Reset;
    FIND.set(edit);
    APP.set(Some(App::new(h, 96.0).unwrap()));
    check(h, edit);
}

fn set(edit: HWND, text: &str) {
    // SAFETY: the buffer outlives this synchronous call to the owned EDIT.
    unsafe { SetWindowTextW(edit, PCWSTR(wide(text).as_ptr())).unwrap() }
}

fn shown(edit: HWND) -> bool {
    // Check the child style itself, since the test parent stays hidden.
    unsafe { GetWindowLongW(edit, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 }
}

#[test]
fn finding_never_uses_a_truncated_or_invalid_prefix() {
    with_find(|_, e| {
        for text in ["x".repeat(1023), "y".repeat(1024), format!("{}📝尾", "z".repeat(1022))] {
            set(e, &text);
            assert_eq!(find_text(), Some(text));
        }
        set(e, "");
        assert_eq!(find_text(), Some(String::new()));
        FIND.set(HWND::default());
        assert_eq!(find_text(), None);
    });
    assert_eq!(decode_find(2, 1, &[65, 0]), None);
    assert_eq!(decode_find(2, 2, &[65, 0xd800]), None);
    assert_eq!(decode_find(2, 3, &[65, 0xd800, 0xdc00]), None);
    assert_eq!(decode_find(3, 3, &[65, 0xd800, 0xdc00]), Some("A𐀀".into()));
}

#[track_caller]
fn selected() -> (u64, u64) {
    with(|a| {
        run_posted(a, |a| a.tab().view.find_note.starts_with('共'));
        a.tab().view.selection()
    })
    .unwrap()
}

#[test]
fn f3_shows_the_control_and_never_uses_a_line_number_as_a_query() {
    with_find(|h, e| {
        with(|a| a.push(Cmd::Insert("123 term 123 term".into(), EditKind::Typing))).unwrap();
        show_find(h, Some(false));
        set(e, "term");
        assert!(find_key(h, VK_RETURN, false, false, false));
        assert_eq!(selected(), (4, 8));
        assert!(find_key(h, VK_ESCAPE, false, false, false));
        assert!(!shown(e));
        find(h, false);
        assert!(shown(e));
        assert_eq!(find_text().as_deref(), Some("term"));
        assert_eq!(selected(), (13, 17));

        show_find(h, Some(true));
        set(e, "123");
        let old = with(|a| a.match_case).unwrap();
        assert!(!find_key(h, VK_C, true, false, false));
        assert_eq!(with(|a| (a.find_open, a.match_case, a.tab().view.selection())), Some((Some(true), old, (13, 17))));
        assert!(find_key(h, VK_F3, false, true, false));
        assert_eq!(find_text().as_deref(), Some("term"));
        assert_eq!(selected(), (4, 8));

        show_find(h, Some(true));
        set(e, "1");
        assert!(find_key(h, VK_RETURN, false, false, false));
        assert!(!shown(e));
        find(h, false);
        assert!(shown(e));
        assert_eq!(find_text().as_deref(), Some("term"));
        assert_eq!(selected(), (4, 8));
        assert!(!find_key(h, VK_C, true, false, true));
        assert_eq!(with(|a| a.match_case), Some(old));
        assert!(find_key(h, VK_C, true, false, false));
        assert_eq!(with(|a| a.match_case), Some(!old));
        assert_eq!(selected(), (13, 17));
    });
}

#[test]
fn f3_after_only_going_to_a_line_presents_an_empty_search() {
    with_find(|h, e| {
        show_find(h, Some(true));
        set(e, "123");
        assert!(find_key(h, VK_RETURN, false, false, false));
        find(h, false);
        assert!(shown(e));
        assert_eq!(find_text().as_deref(), Some(""));
        assert_eq!(with(|a| a.find_open), Some(Some(false)));
    });
}

#[test]
fn altgr_enters_text_while_left_alt_keeps_the_save_as_command() {
    for shift in [false, true] {
        let chord = Mods { ctrl: true, shift, alt: true };
        assert!(shortcut(VK_S, chord, true).is_none());
        assert!(matches!(shortcut(VK_S, chord, false), Some(KeyAction::Command(c)) if c.name == "file.save_as"));
    }
    let alt = Mods { ctrl: false, shift: false, alt: true };
    assert!(shortcut(VK_LEFT, alt, false).is_none());
    assert!(matches!(shortcut(VK_LEFT, Mods { alt: false, ..alt }, false), Some(KeyAction::Editing(_))));
    assert!(matches!(shortcut(VK_BACK, alt, false), Some(KeyAction::Command(c)) if c.name == "edit.undo"));
}

#[test]
fn unattended_start_errors_report_the_real_hresult_without_a_dialog() {
    let error = windows::core::Error::from_hresult(ERROR_ACCESS_DENIED.to_hresult());
    for flag in ["--bench", "--bench-start"] {
        let mut text = String::new();
        assert!(automation_startup_error(Some(flag.as_ref()), &error, |message| text.push_str(message)));
        assert!(text.contains("0x80070005"));
    }
    for flag in [None, Some("--bench-window".as_ref()), Some("--bench-started".as_ref())] {
        assert!(!automation_startup_error(flag, &error, |_| panic!("interactive startup")));
    }
}

#[test]
fn cancelled_sign_out_leaves_the_window_editable_and_skips_a_queued_request() {
    with_find(|h, _| {
        let send = |m| handle(h, m, WPARAM(0), LPARAM(0));
        assert_eq!(send(WM_QUERYENDSESSION), Some(1));
        send(WM_ENDSESSION);
        with(|a| a.push(Cmd::Insert("first".into(), EditKind::Typing))).unwrap();
        assert_eq!(send(WM_QUERYENDSESSION), Some(0));
        send(WM_ENDSESSION);
        let seen = Arc::new(AtomicBool::new(false));
        let done = seen.clone();
        post(move |_| done.store(true, Ordering::Relaxed));
        with(|a| {
            run_posted(a, |_| seen.load(Ordering::Relaxed));
            assert!(!a.quit && a.modals.is_empty() && a.round.is_none());
            a.push(Cmd::Insert(" second".into(), EditKind::Typing));
            assert_eq!(a.tab().buf.doc.snapshot().len(), 12);
        })
        .unwrap();
    });
}

#[test]
fn a_cancelled_retry_must_not_save_again_and_a_confirmed_end_protects_the_last_edit() {
    let area = crate::session::tests::Area::new();
    with_find(|h, _| {
        let send = |m, w| handle(h, m, WPARAM(w), LPARAM(0));
        with(|a| {
            a.begin_session(Some(area.0.clone()));
            run_posted(a, |a| !a.journal.starting());
            a.push(Cmd::Insert("a".into(), EditKind::Typing));
            crate::files::interruption::before_reply(|| {
                a.checkpoint(true);
            });
            a.push(Cmd::Insert("b".into(), EditKind::Typing));
            a.session_ending();
            // A native call can re-enter us while the window is borrowed.
            send(WM_ENDSESSION, 0);
            run_posted(a, |a| a.tab().buf.receipt.is_some());
            assert!(!a.tab().buf.protected() && !a.quit && a.modals.is_empty());
            // A cancelled retry would still own the writer and block this start.
            crate::files::interruption::before_reply(|| {
                a.checkpoint(true);
            });
            a.push(Cmd::Insert("c".into(), EditKind::Typing));
        })
        .unwrap();
        assert_eq!(send(WM_QUERYENDSESSION, 0), Some(0));
        send(WM_ENDSESSION, 1);
        with(|a| {
            assert!(a.tab().buf.protected());
            assert!(!a.quit && a.modals.is_empty());
        })
        .unwrap();
    });
}

#[cfg(not(feature = "bench"))]
#[test]
fn posting_across_attach_and_detach_never_runs_an_abandoned_job() {
    use std::sync::{mpsc, Barrier};
    // detach closes this process's one queue permanently.
    const ARGS: [&str; 4] = [
        "--exact",
        "window::operation_tests::posting_across_attach_and_detach_never_runs_an_abandoned_job",
        "--test-threads=1",
        "--nocapture",
    ];
    const DONE: &str = "queue closed";
    if !std::env::args_os().skip(1).eq(ARGS) {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(ARGS)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let (status, output) = requests_test::window_result(&mut child, Duration::from_secs(60)).unwrap();
        assert!(status.success() && String::from_utf8_lossy(&output).contains(DONE));
        return;
    }
    let (h, _window) = crate::gfx::owned_test_window(320, 128);
    let (send, reply) = mpsc::channel();
    assert!(try_post(move |_| send.send(()).unwrap()));
    let ready = Barrier::new(3);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                ready.wait();
                for _ in 0..32 {
                    let _ = try_post(|_| panic!("abandoned"));
                }
            });
        }
        ready.wait();
        attach(h);
        assert!(pending_jobs());
        detach();
    });
    assert!(!pending_jobs() && !try_post(|_| panic!("after detach")));
    assert_eq!(reply.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(JOBS.lock().unwrap().is_none());
    println!("{DONE}");
}
