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
            release_find_font();
            FIND.set(HWND::default());
            LAST_FIND.take();
            TEST_IME.set(None);
            TEST_CANCEL.set(None);
            UNRESOLVED.set(None);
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
        let prior = sign_out_request();
        let dialog = DialogGuard::enter().unwrap();
        with(|_| assert_eq!(send(WM_QUERYENDSESSION), Some(0))).unwrap();
        assert!(prior.upgrade().is_none());
        let repeated = sign_out_request();
        send(WM_ENDSESSION);
        assert!(repeated.upgrade().is_none());
        drop(dialog);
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
        // The failed startup permanently closed only the child process's queue.
        assert!(JOBS.lock().unwrap().is_some());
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
        failed_startup();
    });
    assert!(!pending_jobs() && !try_post(|_| panic!("after detach")));
    assert_eq!(reply.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    assert!(JOBS.lock().unwrap().is_none());
    println!("{DONE}");
}

#[test]
fn repeated_find_keeps_and_selects_the_entire_query() {
    with_find(|h, e| {
        with(|a| a.push(Cmd::Insert("x term y".into(), EditKind::Typing))).unwrap();
        show_find(h, Some(false));
        for query in ["字📝", "term"] {
            set(e, query);
            show_find(h, Some(false));
            assert_eq!(find_text().as_deref(), Some(query));
            // SAFETY: query is short enough for both offsets in EM_GETSEL's return value.
            let selection = unsafe { SendMessageW(e, windows::Win32::UI::Controls::EM_GETSEL, None, None) };
            assert_eq!(selection.0 as usize, query.encode_utf16().count() << 16);
        }
        assert!(find_key(h, VK_F, false, false, true));
        assert!(find_key(h, VK_F3, false, false, false));
        assert_eq!(selected(), (2, 6));
        show_find(h, Some(true));
        assert_eq!(find_text().as_deref(), Some(""));
    });
}

#[test]
fn scroll_bar_moves_to_the_first_and_last_row() {
    with_find(|h, _| {
        let scroll = |cmd: SCROLLBAR_COMMAND, expected| {
            assert_eq!(handle(h, WM_VSCROLL, WPARAM(cmd.0 as usize), LPARAM(0)), Some(0));
            assert_eq!(with(|a| a.tab().view.top), Some(expected));
        };
        scroll(SB_BOTTOM, 0);
        let last = with(|a| {
            a.push(Cmd::Insert("one\ntwo\nthree".into(), EditKind::Typing));
            a.tab().buf.doc.snapshot().len() - 5
        }).unwrap();
        scroll(SB_BOTTOM, last);
        scroll(SB_TOP, 0);
    });
}

#[test]
fn find_font_follows_dpi_and_survives_a_failed_replacement() {
    with_find(|h, e| {
        let font = || {
            // SAFETY: WM_GETFONT returns the font in use by our live edit.
            HGDIOBJ(unsafe { SendMessageW(e, WM_GETFONT, None, None) }.0 as _)
        };
        let r = RECT { left: 0, top: 0, right: 800, bottom: 600 };
        for dpi in [96, 144, 192, 96] {
            let l = LPARAM((&r as *const RECT) as isize);
            assert_eq!(handle(h, WM_DPICHANGED, WPARAM(dpi | dpi << 16), l), Some(0));
            let live = font();
            assert!(!live.is_invalid());
            let mut data = LOGFONTW::default();
            let size = size_of::<LOGFONTW>() as i32;
            // SAFETY: the control still uses live and data is the requested size.
            assert_eq!(unsafe { GetObjectW(live, size, Some(std::ptr::from_mut(&mut data).cast())) }, size);
            assert_eq!(data.lfHeight, -(14 * dpi as i32 / 96));
            set_find_font(HFONT::default());
            assert_eq!(font(), live);
        }
        release_find_font();
        assert!(FIND_FONT.with_borrow(Option::is_none));
        // SAFETY: restoring a stock font lets us free the last owned one.
        assert_eq!(font(), unsafe { GetStockObject(DEFAULT_GUI_FONT) });
    });
}

#[test]
fn a_queued_ime_result_belongs_only_to_the_copy_and_runs_once() {
    use crate::tab::State;

    with_find(|h, _| {
        with(|a| {
            a.tab_mut().buf.state = State::ReadOnly;
            start_composition(a);
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
        }).unwrap();
        TEST_IME.set(Some(|_| with(|a| {
            apply_composition(a, GCS_RESULTSTR.0, Some("八".into()), None);
            end_composition(a);
        }).unwrap()));
        assert!(!finish_composition(h));
        TEST_IME.set(None);
        with(|a| {
            assert!(!unresolved(a) && a.tab().view.comp.is_none());
            assert_eq!(a.tab().view.queue.len(), 1);
            assert!(a.tab().view.pending_edits());
            assert_eq!(a.tab().buf.doc.snapshot().len(), 0);
            let Ok(question) = a.next_question(None) else { panic!("missing copy question") };
            assert!(matches!(question.ask, Ask::Copy));
            assert!(a.present(question.tab, &question.ask));
            a.answer(|a| a.make_copy(question.tab));
            run_posted(a, |a| a.tab().buf.state != State::Copying);
            assert_eq!(a.tab().buf.state, State::Ready);
            pump_queued(a);
            a.pump();
            let snap = a.tab().buf.doc.snapshot();
            assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), "八".as_bytes());
            assert!(!a.tab().view.pending_edits() && a.modals.is_empty());
        }).unwrap();
    });
}

#[test]
fn a_prior_edit_cannot_claim_the_ime_result_or_make_it_fail() {
    with_find(|h, _| {
        with(|a| {
            a.tab_mut().set_encoding(fastedit_core::Enc::Big5);
            start_composition(a);
            a.tab_mut().view.queue.push_back(Cmd::Insert("先".into(), EditKind::Single));
        }).unwrap();
        assert!(request_completion(h, || {
            with(|a| apply_composition(a, GCS_RESULTSTR.0, Some("後".into()), None)).unwrap();
        }));
        with(|a| {
            assert!(a.tab().view.comp.is_none() && !unresolved(a));
            let snap = a.tab().buf.doc.snapshot();
            assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), fastedit_core::Enc::Big5.encode("先後").unwrap());
            start_composition(a);
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
            a.tab_mut().view.queue.push_back(Cmd::Insert("三".into(), EditKind::Single));
        }).unwrap();
        assert!(!request_completion(h, || {
            with(|a| apply_composition(a, GCS_RESULTSTR.0, Some("🙂".into()), None)).unwrap();
        }));
        with(|a| {
            let snap = a.tab().buf.doc.snapshot();
            assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), fastedit_core::Enc::Big5.encode("先後三").unwrap());
            assert!(unresolved(a) && a.tab().view.comp.is_some());
            assert!(!a.tab().buf.message.is_empty());
        }).unwrap();
    });
}

#[test]
fn a_rejected_result_without_preedit_survives_empty_composition_and_end() {
    with_find(|h, _| {
        with(|a| {
            a.tab_mut().buf.read_only = true;
            start_composition(a);
            apply_composition(a, GCS_RESULTSTR.0 | GCS_COMPSTR.0, Some("候".into()), Some((vec![], 0)));
            end_composition(a);
            assert!(unresolved(a));
            assert_eq!(a.tab().view.comp.as_ref().unwrap().0, "候".encode_utf16().collect::<Vec<_>>());
            assert!(a.tab().buf.message.contains("唯讀") && a.tab().buf.message.contains("Esc"));
        }).unwrap();
        TEST_CANCEL.set(Some(|_| {}));
        assert_eq!(handle(h, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0)), Some(0));
        with(|a| {
            assert!(!a.tab().view.pending_edits() && !unresolved(a));
            assert_eq!(a.tab().buf.doc.snapshot().len(), 0);
        }).unwrap();
    });
}

#[test]
fn escape_cancels_only_the_failed_composition_and_never_a_new_result() {
    with_find(|h, _| {
        let failed = || {
            with(|a| {
                start_composition(a);
                a.tab_mut().view.comp = Some((vec![0x3105], 1));
            }).unwrap();
            assert!(!request_completion(h, || with(end_composition).unwrap()));
            assert_eq!(with(|a| unresolved(a) && a.tab().buf.message.contains("Esc")), Some(true));
        };
        let escape = || handle(h, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0));
        failed();
        TEST_CANCEL.set(Some(|_| {
            with(|a| {
                apply_composition(a, 0, None, None);
                end_composition(a);
            }).unwrap();
        }));
        assert_eq!(escape(), Some(0));
        assert_eq!(with(|a| !unresolved(a) && !a.tab().view.pending_edits() && a.tab().buf.message.contains("取消")), Some(true));
        assert!(key(h, VK_RIGHT, false) && finish_composition(h));

        // Cancellation may synchronously report a result or begin another composition.
        failed();
        TEST_CANCEL.set(Some(|_| with(|a| {
            apply_composition(a, GCS_RESULTSTR.0 | GCS_COMPSTR.0, Some("八".into()), Some((vec![0x3106], 1)));
        }).unwrap()));
        assert_eq!(escape(), Some(0));
        TEST_CANCEL.set(None);
        with(|a| {
            let snap = a.tab().buf.doc.snapshot();
            assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), "八".as_bytes());
            assert_eq!(a.tab().view.comp, Some((vec![0x3106], 1)));
        }).unwrap();
    });
}

#[test]
fn a_nested_resize_uses_the_latest_size_and_dpi_before_the_next_message() {
    with_find(|h, edit| {
        let send_size = |x: isize, y: isize| handle(h, WM_SIZE, WPARAM(0), LPARAM(x | y << 16));
        let mut rect = RECT::default();
        // SAFETY: the suggested rectangle is a valid copy on the caller's stack.
        unsafe { GetWindowRect(h, &mut rect).unwrap() };
        let send_dpi = |dpi| handle(h, WM_DPICHANGED, WPARAM(dpi), LPARAM(std::ptr::from_ref(&rect) as isize));
        with(|_| {
            assert_eq!(send_size(80, 60), Some(0));
            assert_eq!(send_dpi(120), Some(0));
            assert_eq!(send_dpi(144), Some(0));
            assert_eq!(send_size(707, 405), Some(0));
        }).unwrap();
        assert_eq!(handle(h, WM_ERASEBKGND, WPARAM(0), LPARAM(0)), Some(1));
        assert_eq!(with(|a| (a.size, a.dpi)), Some(((707, 405), 144.0)));
        let mut control = RECT::default();
        // SAFETY: this is the owned child and its current position.
        unsafe { GetWindowRect(edit, &mut control).unwrap() };
        assert_eq!(control.right - control.left, 465);
        assert_eq!(with(|a| a.strip.height() as i32), Some(FIND_BELOW.get()));
        with(|_| { send_size(1, 2); }).unwrap();
        send_size(800, 600);
        assert_eq!(with(|a| a.size), Some((800, 600)));
    });
}

#[test]
fn wheel_zoom_accumulates_fractional_steps_separately_from_scroll() {
    with_find(|h, _| {
        let size = || with(|a| a.gfx.font_size).unwrap();
        let start = size();
        // Screen position outside the tab strip.
        let mut p = POINT { x: 20, y: 450 };
        assert!(unsafe { ClientToScreen(h, &mut p) }.as_bool());
        let point = LPARAM(((p.y as u16 as isize) << 16) | p.x as u16 as isize);
        let turn = |delta: i16, control: bool| {
            let keys = if control { 8 } else { 0 };
            handle(h, WM_MOUSEWHEEL, WPARAM((delta as u16 as usize) << 16 | keys), point)
        };
        for d in [30, 30, -15, 45] {
            assert_eq!(turn(d, true), Some(0));
            assert_eq!(size(), start);
        }
        turn(10, false);
        assert_eq!(size(), start);
        turn(30, true);
        assert_eq!(size(), start + 1.0);
        turn(-240, true);
        assert_eq!(size(), start - 1.0);
        turn(120, true);
        assert_eq!(size(), start);
    });
}

#[test]
fn a_partial_drop_reports_unread_names_and_still_offers_the_readable_files() {
    with_find(|h, _| {
        let _guard = DialogGuard::enter().unwrap();
        let paths = vec![PathBuf::from(r"C:\FastEdit-test\drop.txt"); fastedit_core::tabs::ASK_ABOVE + 1];
        accept_drop(h, paths.len() as u32 + 3, paths.clone());
        with(|a| {
            let questions = &mut a.modals;
            assert_eq!(questions.len(), 2);
            assert!(questions.iter().any(|m| matches!(&m.ask, Ask::ManyFiles(p) if *p == paths)));
            assert!(questions.iter().any(|m| matches!(&m.ask, Ask::Error(msg) if msg.contains("3 個") && msg.contains("拖放"))));
            questions.clear();
        }).unwrap();
        accept_drop(h, 2, vec![]);
        with(|a| {
            assert_eq!(a.modals.len(), 1);
            assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(msg) if msg.contains("2 個")));
            assert_eq!(a.tabs.len(), 1);
        }).unwrap();
    });
}

#[test]
fn write_retries_only_open_and_checks_the_sequence_once_after_acquisition() {
    for (busy, current, expected, attempts) in [
        (2, 9, ClipboardWrite::Done, 3),
        (2, 10, ClipboardWrite::Changed, 3),
        (3, 9, ClipboardWrite::Failed, 3),
        (0, 9, ClipboardWrite::Done, 1),
    ] {
        let (mut tries, mut pauses, mut writes, mut reads, mut closes) = (0, 0, 0, 0, 0);
        let held = Cell::new(false);
        let result = write_with_retry(Some(9), || {
            tries += 1;
            if tries <= busy {
                Err(windows::core::Error::from_hresult(ERROR_ACCESS_DENIED.to_hresult()))
            } else {
                held.set(true);
                Ok(())
            }
        }, |d| {
            assert_eq!(d, Duration::from_millis(1));
            pauses += 1;
        }, || {
            assert!(held.get());
            reads += 1;
            current
        }, || {
            assert!(held.get());
            writes += 1;
            true
        }, || {
            assert!(held.replace(false));
            closes += 1;
        });
        assert_eq!((result, tries, pauses), (expected, attempts, attempts - 1));
        assert_eq!((reads, writes, closes), (i32::from(busy < 3), i32::from(expected == ClipboardWrite::Done), i32::from(busy < 3)));
        assert!(!held.get());
    }
}

#[test]
fn busy_clipboard_retries_are_short_bounded_and_visible_on_failure() {
    with_find(|h, _| {
        let before = with(|a| a.tab().buf.doc.revision());
        for (err, busy, attempts, success) in [
            (ERROR_ACCESS_DENIED, 0, 1, true),
            (ERROR_ACCESS_DENIED, 2, 3, true),
            (ERROR_BUSY, 1, 2, true),
            (ERROR_ACCESS_DENIED, 3, 3, false),
            (ERROR_INVALID_HANDLE, 1, 1, false),
        ] {
            with(|a| a.tab_mut().buf.message.clear()).unwrap();
            let (mut called, mut waits) = (0, Vec::new());
            let opened = open_for_paste(h, || {
                called += 1;
                if called <= busy { Err(windows::core::Error::from_hresult(err.to_hresult())) } else { Ok(()) }
            }, |d| waits.push(d));
            assert_eq!(opened, success);
            assert_eq!(called, attempts);
            assert_eq!(waits, vec![Duration::from_millis(1); attempts - 1]);
            assert_eq!(with(|a| a.tab().buf.message.contains("剪貼簿")), Some(!success));
            assert_eq!(with(|a| a.tab().buf.doc.revision()), before);
        }
    });
}

#[test]
fn goto_keeps_invalid_input_and_accepts_full_width_digits_and_grouping() {
    with_find(|h, e| {
        show_find(h, Some(true));
        for text in ["", "０", "-1", "+1", "1,,000", ",2", "1,2", "12，", "18446744073709551616"] {
            set(e, text);
            assert!(find_key(h, VK_RETURN, false, false, false));
            assert!(shown(e));
            assert_eq!(find_text().as_deref(), Some(text));
            assert_eq!(with(|a| a.find_open == Some(true) && a.tab().buf.message.contains("行號")), Some(true));
        }
        set(e, " ２ ");
        assert!(find_key(h, VK_RETURN, false, false, false));
        assert!(!shown(e));
    });
    for (text, n) in [("１，２３４", 1234), ("1,２３４,567", 1234567), ("18446744073709551615", u64::MAX)] {
        assert_eq!(line_number(text), Some(n));
    }
}

#[test]
fn rejected_commit_is_reported_even_when_another_composition_replaces_the_preedit() {
    for together in [true, false] {
        with_find(|_, _| with(|a| {
            a.tab_mut().set_encoding(fastedit_core::Enc::Big5);
            start_composition(a);
            let next = (vec![0x3106], 1);
            if together {
                apply_composition(a, GCS_RESULTSTR.0 | GCS_COMPSTR.0, Some("🙂".into()), Some(next.clone()));
            } else {
                apply_composition(a, GCS_RESULTSTR.0, Some("🙂".into()), None);
                end_composition(a);
                start_composition(a);
                apply_composition(a, GCS_COMPSTR.0, None, Some(next.clone()));
            }
            assert_eq!(a.tab().view.comp, Some(next));
            assert!(a.tab().buf.message.contains("未插入"));
            apply_composition(a, GCS_RESULTSTR.0, Some("八".into()), None);
            end_composition(a);
            assert!(!unresolved(a) && a.tab().view.comp.is_none());
            assert!(a.modals.iter().any(|m| matches!(&m.ask, Ask::Error(s) if s.contains("未插入"))));
            let snap = a.tab().buf.doc.snapshot();
            assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), fastedit_core::Enc::Big5.encode("八").unwrap());
        }).unwrap());
    }
}
