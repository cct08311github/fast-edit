use super::*;
use windows::Win32::Foundation::HGLOBAL;
use windows::Win32::UI::Shell::DROPFILES;
use crate::instance::{request, Listener};
use fast_protocol::{Action, Code, Receiver};
use std::sync::Arc;

#[path = "../../tests/support/process.rs"]
mod process;

pub(super) fn window_result(
    child: &mut std::process::Child, limit: Duration,
) -> std::io::Result<(std::process::ExitStatus, Vec<u8>)> {
    use std::io::{self, Read};
    let guard = process::ChildGuard(child);
    let stdout = guard.0.stdout.take().expect("test output pipe");
    let reader = std::thread::Builder::new().spawn(move || {
        let mut data = Vec::new();
        stdout.take(1024 * 1024).read_to_end(&mut data)?;
        io::Result::Ok(data)
    })?;
    let start = Instant::now();
    let result = loop {
        match guard.0.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Err(e) => break Err(e),
            Ok(None) if start.elapsed() >= limit => break Err(io::ErrorKind::TimedOut.into()),
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
        }
    };
    // Killing and reaping our own child also closes its output on timeout.
    drop(guard);
    let output = reader.join().expect("window test stdout");
    Ok((result?, output?))
}

const CLASS: PCWSTR = w!("FastEditShowRequestTest");

// Exercise the real handlers, including messages sent inside SW_RESTORE.
// Leave painting to Windows: a complete editor frame would start tidy_once.
extern "system" fn test_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_APP | WM_SIZE | WM_SETFOCUS | WM_KILLFOCUS | WM_CHAR | WM_DESTROY => wndproc(h, m, w, l),
        WM_MBUTTONDOWN | WM_MBUTTONUP | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_CAPTURECHANGED | WM_CANCELMODE
            | WM_COMMAND | WM_ENTERMENULOOP => wndproc(h, m, w, l),
        WM_TIMER if w.0 == JOB_TIMER => wndproc(h, m, w, l),
        // SAFETY: forward the original parameters of this window's message.
        _ => unsafe { DefWindowProcW(h, m, w, l) },
    }
}

struct Window {
    inst: HINSTANCE,
    h: HWND,
}

impl Drop for Window {
    fn drop(&mut self) {
        MAIN.store(0, Ordering::Relaxed);
        drop(APP.take());
        // SAFETY: the test owns this class and window on the creating thread.
        unsafe {
            if !self.h.is_invalid() {
                let _ = DestroyWindow(self.h);
            }
            let _ = UnregisterClassW(CLASS, Some(self.inst));
        }
    }
}

#[test]
fn the_crash_box_is_on_top_and_says_what_happens_next() {
    for flag in [MB_TASKMODAL, MB_SETFOREGROUND, MB_TOPMOST] {
        assert_eq!(PANIC_BOX.0 & flag.0, flag.0);
    }
    let text = panic_text("here", true);
    assert!(text.contains("按下「確定」後程式會關閉") && text.contains("若有備份，下次開啟會還原最近一次備份") && text.contains("here"));
}

#[test]
fn internal_refresh_never_consumes_an_invalidated_region_as_unchanged() {
    // Use a separate native control and an in-memory editor. No other
    // jobs or timers share this window. Leave private-copy cleanup off.
    let (h, _window) = crate::gfx::owned_test_window(320, 128);
    struct ResetPaint;
    impl Drop for ResetPaint {
        fn drop(&mut self) {
            INTERNAL_PAINT.set(None);
        }
    }
    let _reset = ResetPaint;
    let mut a = App::new(h, 96.0).unwrap();
    a.size = (320, 128);
    a.here().push(crate::edit::Cmd::Insert("test".into(), fastedit_core::EditKind::Typing));
    a.tab_mut().buf.opening = 1;
    // SAFETY: all calls use this thread's test window. Pair BeginPaint with
    // EndPaint before assertions and remove only this window's paint messages.
    unsafe {
        background_refresh(h);
        assert!(INTERNAL_PAINT.get().is_none(), "hidden window");
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(h);
        let at = a.paint();
        assert!(at.is_some() && a.frame_complete && a.gfx.has_frame(a.dpi));
        let mut next = || {
            let mut msg = MSG::default();
            assert!(PeekMessageW(&mut msg, Some(h), WM_PAINT, WM_PAINT, PM_REMOVE).as_bool());
            let before = a.unchanged_refreshes;
            let mut ps = PAINTSTRUCT::default();
            let internal = begin_paint(h, &mut ps);
            let caret = a.paint_window(internal);
            let _ = EndPaint(h, &ps);
            assert!(INTERNAL_PAINT.get().is_none());
            assert!(a.frame_complete);
            assert_eq!(caret, at);
            assert_eq!(a.unchanged_refreshes - before, u64::from(internal));
            internal
        };
        background_refresh(h);
        assert!(next());
        // An ordinary expose may be combined with an internal request.
        background_refresh(h);
        let area = RECT { left: 2, top: 5, right: 80, bottom: 60 };
        assert!(InvalidateRect(Some(h), Some(&area), false).as_bool());
        assert!(!next());
        invalidate(h);
        background_refresh(h);
        assert!(!next());
        background_refresh(h);
        invalidate(h);
        assert!(!next());
        background_refresh(h);
        assert!(next());
        assert_eq!(a.unchanged_refreshes, 2);
    }
}

#[test]
fn a_stuck_window_test_is_stopped_and_reaped() {
    const NAME: &str = "window::requests_test::a_stuck_window_test_is_stopped_and_reaped";
    if std::env::var_os("FASTEDIT_STUCK_WINDOW_TEST").is_some_and(|value| value == NAME) {
        std::thread::sleep(Duration::from_secs(15));
        return;
    }
    let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
    cmd.args(["--exact", NAME, "--nocapture"]).env("FASTEDIT_STUCK_WINDOW_TEST", NAME);
    let mut child = cmd.stdout(std::process::Stdio::piped()).spawn().unwrap();
    let error = window_result(&mut child, Duration::from_secs(1)).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    assert!(child.try_wait().unwrap().is_some());
}

#[test]
fn show_restores_the_minimized_window_and_updates_the_editor() {
    // Other tests have background workers that can still post to the global
    // queue after their assertions. Give this window its own queue and timer.
    const ARGS: [&str; 4] = [
        "--exact",
        "window::requests_test::show_restores_the_minimized_window_and_updates_the_editor",
        "--test-threads=1",
        "--nocapture",
    ];
    const DONE: &str = "editor window queue verified";
    if !std::env::args_os().skip(1).eq(ARGS) {
        let mut child = std::process::Command::new(std::env::current_exe().unwrap())
            .args(ARGS)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .unwrap();
        let (status, output) = window_result(&mut child, Duration::from_secs(60)).unwrap();
        assert!(status.success() && String::from_utf8_lossy(&output).contains(DONE));
        return;
    }
    assert!(!pending_jobs());
    assert_eq!(MAIN.load(Ordering::Relaxed), 0);
    assert!(with(|_| ()).is_none());
    // SAFETY: the class name and procedure are static. Only this thread's
    // test window is used, and the guard outlives the single dispatch.
    unsafe {
        let inst = GetModuleHandleW(None).unwrap().into();
        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(test_proc),
            hInstance: inst,
            lpszClassName: CLASS,
            ..Default::default()
        };
        assert_ne!(RegisterClassExW(&class), 0);
        let mut window = Window { inst, h: HWND::default() };
        window.h =
            CreateWindowExW(WS_EX_TOOLWINDOW, CLASS, None, WS_OVERLAPPEDWINDOW, 0, 0, 320, 200, None, None, Some(inst), None)
                .unwrap();
        let h = window.h;
        let mut app = App::new(h, GetDpiForWindow(h) as f32).unwrap();
        app.focused = GetFocus() == h;
        APP.set(Some(app));
        let _ = ShowWindow(h, SW_SHOWNOACTIVATE);
        let _ = ShowWindow(h, SW_SHOWMINNOACTIVE);
        assert!(IsIconic(h).as_bool());
        background_refresh(h);
        assert!(INTERNAL_PAINT.get().is_none(), "minimized window");
        let minimized = with(|a| a.size).unwrap();

        let early = Arc::new(AtomicBool::new(false));
        let received = early.clone();
        post(move |_| received.store(true, Ordering::Relaxed));
        attach(h);
        let mut first = MSG::default();
        assert!(PeekMessageW(&mut first, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
        DispatchMessageW(&first);
        assert!(early.load(Ordering::Relaxed));

        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
        assert!(IsIconic(h).as_bool());
        let mut message = MSG::default();
        assert!(PeekMessageW(&mut message, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
        assert_eq!((message.hwnd, message.message), (h, WM_APP));
        DispatchMessageW(&message);

        assert!(IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool());
        let mut client = RECT::default();
        GetClientRect(h, &mut client).unwrap();
        assert!(client.right > 0 && client.bottom > 0);
        let restored = (client.right as u32, client.bottom as u32);
        assert_ne!(minimized, restored);
        assert_eq!(with(|a| (a.size, a.front_requested)), Some((restored, false)));
        // Windows can deny foreground activation on a CI desktop.
        if GetFocus() == h {
            assert_eq!(with(|a| a.focused), Some(true));
        }

        exercise_queue(h);
        exercise_menus(h);
        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));
        exercise_capture(h);
        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));
        exercise_dialogs(h);
        exercise_conversion_commands(h);
        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));

        // This isolated test window has no IME result to deliver. A
        // completion request alone must not be treated as committed text.
        let old = ImmAssociateContext(h, HIMC::default());
        assert_eq!(handle(h, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
        assert_eq!(with(|a| a.tab().view.pending_edits()), Some(true));
        assert!(!key(h, VK_RIGHT, false));
        assert_eq!(handle(h, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
        assert_eq!(with(|a| a.tab().view.comp.is_none()), Some(true));
        let tab = with(|a| {
            a.tab_mut().view.comp = Some((vec![0x3105], 1));
            a.id()
        }).unwrap();
        assert!(!finish_composition(h));
        commands::invoke(h, commands::by_name("file.close").unwrap());
        assert_eq!(with(|a| (a.id(), a.tab().view.comp.clone())), Some((tab, Some((vec![0x3105], 1)))));
        assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
        assert_eq!(with(|a| a.quit || a.round.is_some()), Some(false));
        with(|a| a.tab_mut().view.comp = None);
        assert!(finish_composition(h));
        exercise_completion(h);
        exercise_no_text(h);
        exercise_close_composition(h);
        let _ = ImmAssociateContext(h, old);

        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));
        exercise_control_characters(h);

        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));
        exercise_delayed_open(h);

        // A blank isolated app, so WM_CLOSE has no save questions.
        APP.set(Some(App::new(h, GetDpiForWindow(h) as f32).unwrap()));
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
        assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
        assert!(IsWindow(Some(h)).as_bool());
        assert_eq!(with(|a| a.quit), Some(false));
        assert_eq!(handle(h, WM_APP, WPARAM(0), LPARAM(0)), Some(0));
        assert_eq!(with(|a| a.front_requested), Some(false));
        assert!(!pending_jobs());
        exercise_reopening(h);
        let (tx, rx) = std::sync::mpsc::channel::<()>();
        post(move |_| tx.send(()).unwrap());
        assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
        assert!(!IsWindow(Some(h)).as_bool());
        window.h = HWND::default();
        assert_eq!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
        resume_after_failed_close(h);
        assert_eq!(MAIN.load(Ordering::Relaxed), 0);
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::BUSY);
        struct Probe;
        impl Drop for Probe {
            fn drop(&mut self) {
                assert!(JOBS.try_lock().is_ok(), "rejected job dropped under queue lock");
            }
        }
        let probe = Probe;
        assert!(!try_post(move |_| {
            drop(probe);
            panic!("late callback");
        }));
        assert!(JOBS.lock().unwrap().is_none());
    }
    println!("{DONE}");
}

fn exercise_delayed_open(h: HWND) {
    use fast_protocol::{FileRef, Open, Place};
    use fastedit_core::Access;
    let area = crate::session::tests::Area::new();
    let path = area.0.join("deferred.txt");
    std::fs::write(&path, b"opened").unwrap();
    let place = Place { file: FileRef::new(path.to_str().unwrap()), line: None, column: None, page: None };
    let open = request(Action::Open(Open { files: vec![place], temporary: true }));
    let old_key = KEY.replace(None);
    let original = with(|a| {
        start_composition(a);
        a.tab_mut().view.comp = Some((vec![0x3105], 1));
        a.id()
    }).unwrap();
    assert_eq!(Listener.take(open.clone(), std::process::id()).code, Code::TAKEN);
    let mut delayed = MSG::default();
    // SAFETY: hold the posted message for this thread's isolated window.
    unsafe {
        assert!(PeekMessageW(&mut delayed, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
    }
    let tick = || assert_eq!(handle(h, WM_TIMER, WPARAM(0), LPARAM(0)), Some(0));
    tick();
    with(|a| {
        assert!(a.requests.len() == 1 && a.tabs.len() == 1);
        assert!(a.tab().view.comp.is_some() && a.tab().buf.wanted().is_none());
    }).unwrap();
    assert_eq!(Listener.take(open.clone(), std::process::id()).code, Code::TAKEN);
    tick();
    with(|a| {
        assert_eq!(a.requests.len(), 1);
        apply_composition(a, GCS_RESULTSTR.0, Some("中".into()), None);
        end_composition(a);
        assert!(!a.tab().view.pending_edits());
    }).unwrap();
    KEY.set(None);
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        tick();
        if with(|a| a.tab().buf.path.as_deref() == Some(&path) && a.tab().buf.state == crate::tab::State::Ready) == Some(true) {
            break;
        }
        assert!(Instant::now() < until, "timer did not finish the deferred open");
        std::thread::sleep(Duration::from_millis(5));
    }
    // SAFETY: dispatch the old, pointer-free wake after the timer did the work.
    unsafe { DispatchMessageW(&delayed) };
    assert_eq!(Listener.take(open, std::process::id()).code, Code::TAKEN);
    tick();
    with(|a| {
        assert!(a.requests.is_empty() && a.modals.is_empty() && a.tabs.len() == 2);
        let old = &a.tabs[a.at(original).unwrap()];
        let text = old.buf.doc.snapshot();
        assert_eq!(text.read(0, text.len(), Access::Block).unwrap(), "中".as_bytes());
        let opened = a.tab().buf.doc.snapshot();
        assert_eq!(opened.read(0, opened.len(), Access::Block).unwrap(), b"opened");
        assert!(a.tab().buf.temporary && a.recent_files.files.is_empty());
    }).unwrap();
    assert_eq!(Listener::queue_usage(), (0, 0, 0, 0));
    KEY.set(old_key);
    drop(APP.take());
}

fn exercise_reopening(h: HWND) {
    use fast_protocol::{FileRef, Open, Place};

    with(|a| {
        a.quit_asked();
        assert!(a.may_quit() && Listener::finish(a));
    }).unwrap();
    assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::BUSY);
    resume_after_failed_close(h);
    assert_eq!(with(|a| a.quit), Some(false));

    let place = Place { file: FileRef::new(r"C:\FastEdit-test\pending.txt"), line: None, column: None, page: None };
    assert_eq!(Listener.take(request(Action::Open(Open { files: vec![place], temporary: true })), std::process::id()).code, Code::TAKEN);
    assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
    assert_eq!(with(|a| a.quit), Some(false));
    // No file access. Model an IME session beginning before the open.
    with(|a| a.tab_mut().view.comp = Some((vec![0x3105], 1))).unwrap();
    assert_eq!(handle(h, WM_APP, WPARAM(0), LPARAM(0)), Some(0));
    with(|a| {
        assert_eq!(a.requests.len(), 1);
        assert!(a.tab().view.comp.is_some() && !a.front_requested);
        a.tab_mut().view.comp = None;
        a.requests.clear();
        // A quit waiting for the next visit to modals.
        a.quit_asked();
        assert!(a.quit);
    }).unwrap();
    assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
    assert_eq!(handle(h, WM_APP, WPARAM(0), LPARAM(0)), Some(0));
    assert_eq!(with(|a| (a.quit, a.front_requested)), Some((false, false)));
    assert!(!pending_jobs());
}

// Model synchronous callbacks from ImmNotifyIME without depending on
// a particular installed keyboard. Run inside the isolated window process.
fn exercise_completion(h: HWND) {
    let start = || with(|a| a.tab_mut().view.comp = Some((vec![0x3105], 1))).unwrap();
    let end = || assert_eq!(handle(h, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    let bytes = || with(|a| {
        let snap = a.tab().buf.doc.snapshot();
        snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap()
    }).unwrap();
    let mut expected = bytes();
    start();
    assert!(!request_completion(h, end));
    assert_eq!(with(|a| a.tab().view.comp.clone()), Some(Some((vec![0x3105], 1))));
    start();
    assert!(!request_completion(h, || {
        assert!(!finish_composition(h));
        // No associated context. The editor must report the failed read,
        // not run the original command after the error is acknowledged.
        composition(h, GCS_RESULTSTR.0);
        end();
    }));
    with(|a| {
        assert_eq!(a.modals.len(), 1);
        assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::Error(_)));
    }).unwrap();
    assert_eq!(bytes(), expected);

    for (flags, next, completed) in [
        (GCS_RESULTSTR.0 | GCS_COMPSTR.0, None, false),
        (GCS_RESULTSTR.0 | GCS_COMPSTR.0, Some((vec![0x3105], 1)), false),
        (GCS_RESULTSTR.0, None, true),
    ] {
        start();
        let again = next.is_some();
        let done = request_completion(h, || {
            with(|a| apply_composition(a, flags, Some("八".into()), next)).unwrap();
            if !again {
                end();
            }
        });
        assert_eq!(done, completed);
        assert_eq!(with(|a| a.tab().view.comp.is_some()), Some(flags & GCS_COMPSTR.0 != 0));
        expected.extend("八".as_bytes());
        assert_eq!(bytes(), expected);
        if again {
            end();
        }
    }

    // One synchronous notification can deliver several results. A change
    // due to the other result or to earlier queued input is insufficient.
    use fastedit_core::Enc;
    with(|a| {
        a.new_tab();
        a.tab_mut().set_encoding(Enc::Big5);
        assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Big5);
    }).unwrap();
    let send = |text: &str| with(|a| apply_composition(a, GCS_RESULTSTR.0, Some(text.into()), None)).unwrap();
    for (results, committed, accepted) in [
        (["八", "🙂"], "八", false),
        (["🙂", "九"], "八九", false),
        (["十", "一"], "八九十一", true),
        (["二", ""], "八九十一二", false),
    ] {
        start();
        let done = request_completion(h, || {
            for result in results {
                send(result);
            }
            end();
        });
        assert_eq!(done, accepted);
        assert_eq!(with(|a| a.tab().view.comp.is_some()), Some(!accepted));
        assert_eq!(bytes(), Enc::Big5.encode(committed).unwrap());
    }
    start();
    with(|a| a.tab_mut().view.queue.push_back(Cmd::Insert("三".into(), EditKind::Typing))).unwrap();
    assert!(!request_completion(h, || {
        send("🙂");
        end();
    }));
    assert_eq!(bytes(), Enc::Big5.encode("八九十一二三").unwrap());
    assert_eq!(with(|a| a.tab().view.queue.is_empty()), Some(true));
    assert_eq!(with(|a| a.tab().view.comp.clone()), Some(Some((vec![0x3105], 1))));

    start();
    assert!(!request_completion(h, || {
        send("四");
        assert_eq!(handle(h, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
        end();
    }));
    assert_eq!(bytes(), Enc::Big5.encode("八九十一二三四").unwrap());
}

// An input method that only ends the composition: saving, closing and dropping
// do nothing then, and say so.
fn exercise_no_text(h: HWND) {
    fn only_end(h: HWND) {
        assert_eq!(handle(h, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    }
    APP.set(Some(App::new(h, unsafe { GetDpiForWindow(h) } as f32).unwrap()));
    TEST_IME.set(Some(only_end));
    let start = || with(|a| {
        a.tab_mut().view.comp = Some((vec![0x3105], 1));
        a.tab_mut().buf.message.clear();
    }).unwrap();
    let told = || with(|a| {
        assert_eq!(a.tab().buf.message, NOT_SENT);
        assert_eq!(a.tab().view.comp, Some((vec![0x3105], 1)));
        assert!(a.modals.is_empty() && !a.quit && a.round.is_none());
        assert_eq!((a.tabs.len(), a.tab().buf.wanted().is_none()), (1, true));
    }).unwrap();
    start();
    assert!(mouse::context_menu(h, LPARAM(-1)));
    told();
    start();
    commands::invoke(h, commands::by_name("file.save").unwrap());
    told();
    start();
    assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
    told();
    start();
    assert_eq!(handle(h, WM_DROPFILES, WPARAM(dropped().0 as usize), LPARAM(0)), Some(0));
    told();
    // The IME has already sent END and there is no context left to cancel.
    // Explicit Escape releases the stale preedit and a real click works again.
    assert_eq!(handle(h, WM_KEYDOWN, WPARAM(VK_ESCAPE.0 as usize), LPARAM(0)), Some(0));
    assert_eq!(with(|a| a.tab().view.comp.is_none() && !unresolved(a)), Some(true));
    with(|a| { a.size = (800, 600); a.lay_strip(); }).unwrap();
    let point = LPARAM((300 << 16) | 90);
    // SAFETY: only coordinates sent to the owned test window.
    unsafe { SendMessageW(h, WM_LBUTTONDOWN, Some(WPARAM(1)), Some(point)) };
    assert_eq!(with(|a| a.selecting == Some(a.id())), Some(true));
    unsafe { SendMessageW(h, WM_LBUTTONUP, Some(WPARAM(0)), Some(point)) };
    assert_eq!(with(|a| a.selecting), Some(None));
    TEST_IME.set(None);
}

/// What Windows hands over when one file is dropped.
fn dropped() -> HGLOBAL {
    let names: Vec<u16> = "C:\\FastEdit-test\\dropped.txt\0\0".encode_utf16().collect();
    let head = size_of::<DROPFILES>();
    // SAFETY: the block holds the header and the names; DragFinish frees it.
    unsafe {
        let m = GlobalAlloc(GMEM_MOVEABLE, head + names.len() * 2).unwrap();
        let p = GlobalLock(m) as *mut u8;
        assert!(!p.is_null());
        p.cast::<DROPFILES>().write_unaligned(DROPFILES { pFiles: head as u32, fWide: true.into(), ..Default::default() });
        std::ptr::copy_nonoverlapping(names.as_ptr().cast::<u8>(), p.add(head), names.len() * 2);
        let _ = GlobalUnlock(m);
        m
    }
}

// Through the window's own messages, with the keys the thread sees as held.
fn exercise_control_characters(h: HWND) {
    let hold = |held: &[VIRTUAL_KEY]| {
        let mut keys = [0u8; 256];
        for k in held {
            keys[k.0 as usize] = 0x80;
        }
        // SAFETY: a complete key table for this thread only.
        unsafe { SetKeyboardState(&keys) }.unwrap();
    };
    // SAFETY: an ordinary character for this thread's own window.
    let send = |c: u16| unsafe { SendMessageW(h, WM_CHAR, Some(WPARAM(c as usize)), Some(LPARAM(0))) };
    let text = || with(|a| {
        let snap = a.tab().buf.doc.snapshot();
        String::from_utf8(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap()).unwrap()
    }).unwrap();
    hold(&[]);
    send(b'a' as u16);
    send(b'b' as u16);
    with(|a| a.push(Cmd::SelectAll)).unwrap();
    // Ctrl+H, Ctrl+I, Ctrl+M; then what Ctrl+Backspace and Ctrl+Enter send.
    hold(&[VK_CONTROL]);
    for c in [8, 9, 13, 127, 10] {
        send(c);
        assert_eq!(text(), "ab", "character {c}");
    }
    // AltGr types.
    with(|a| a.push(Cmd::Select(2, 2))).unwrap();
    hold(&[VK_CONTROL, VK_MENU]);
    send(9);
    send(b'@' as u16);
    assert_eq!(text(), "ab\t@");
    hold(&[]);
    send(8);
    send(13);
    assert_eq!(text(), "ab\t\r\n");

    let (high, low) = (0xD83D, 0xDE00);
    send(high);
    send(low);
    assert_eq!(text(), "ab\t\r\n😀");
    for c in [8, 13, 27, 127] {
        send(high);
        send(c);
        let after = text();
        send(low);
        assert_eq!(text(), after, "orphaned low surrogate after {c}");
    }
    hold(&[VK_CONTROL]);
    send(high);
    send(9);
    hold(&[]);
    let after = text();
    send(low);
    assert_eq!(text(), after);
    send(high);
    assert_eq!(handle(h, WM_KILLFOCUS, WPARAM(0), LPARAM(0)), Some(0));
    assert_eq!(handle(h, WM_SETFOCUS, WPARAM(0), LPARAM(0)), Some(0));
    send(low);
    assert_eq!(text(), after);
    send(high);
    assert_eq!(handle(h, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    assert_eq!(handle(h, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    send(low);
    assert_eq!(text(), after);
    send(high);
    with(App::new_tab).unwrap();
    send(low);
    assert!(text().is_empty());

    // A translated control code must not undo the quit just requested
    // by a shortcut. Genuine typing must still cancel the pending quit.
    // Start fresh so no earlier dirty tab can precede the saving tab.
    APP.set(Some(App::new(h, 96.0).unwrap()));
    with(|a| {
        a.tab_mut().buf.pretend_writing(None);
        a.quit_asked();
        assert!(a.closing_after_save());
    }).unwrap();
    hold(&[VK_CONTROL]);
    for c in [8, 9, 13, 17, 23, 127] {
        send(c);
        assert_eq!(with(|a| a.closing_after_save()), Some(true));
    }
    hold(&[]);
    send(b'x' as u16);
    assert_eq!(with(|a| a.round.is_none()), Some(true));
    with(|a| a.tab_mut().buf.pretend_idle()).unwrap();
    assert_eq!(text(), "x");

    // Model the translation of Ctrl+Alt+S on a keyboard with an AltGr
    // mapping. Dispatch the key through the real window procedure, but
    // defer questions so no Save As dialog opens.
    let _guard = DialogGuard::enter().unwrap();
    let mut expected = text();
    for alt in [VK_LMENU, VK_RMENU] {
        for (shift, c) in [(false, 'ś'), (true, 'Ś')] {
            let mut held = vec![VK_CONTROL, VK_MENU, alt];
            if shift {
                held.push(VK_SHIFT);
            }
            hold(&held);
            let mut translated = false;
            let mut dispatched = false;
            let m = MSG { hwnd: h, message: WM_KEYDOWN, wParam: WPARAM(VK_S.0 as usize), ..Default::default() };
            route_message(h, &m, |_| translated = true, |m| {
                dispatched = true;
                wndproc(h, m.message, m.wParam, m.lParam);
            });
            assert!(dispatched);
            assert_eq!(translated, alt == VK_RMENU);
            if translated {
                let system = MSG { message: WM_SYSKEYDOWN, lParam: LPARAM(1 << 29), ..m };
                let mut translated_system = false;
                route_message(h, &system, |_| translated_system = true, |m| {
                    assert_eq!(handle(h, m.message, m.wParam, m.lParam), None);
                });
                assert!(translated_system && !ALT_COMMAND.get());
                send(c as u16);
                expected.push(c);
            }
            with(|a| {
                if alt == VK_LMENU {
                    assert!(matches!(a.modals.pop_front().unwrap().ask, Ask::SaveAs));
                }
                assert!(a.modals.is_empty());
            }).unwrap();
            assert_eq!(text(), expected);
            // Other windows and unbound keys must still translate.
            for msg in [MSG { hwnd: HWND::default(), ..m }, MSG { wParam: WPARAM(VK_F24.0 as usize), ..m }] {
                let mut used = false;
                route_message(h, &msg, |_| used = true, |_| {});
                assert!(used);
            }
        }
    }
    // On this untitled document the command can only explain why a file is required.
    // Neither the F6 key nor releasing Alt may invoke Windows' menu or window switch.
    hold(&[VK_MENU, VK_LMENU]);
    let f6 = MSG { hwnd: h, message: WM_SYSKEYDOWN, wParam: WPARAM(VK_F6.0 as usize), lParam: LPARAM(1 << 29), ..Default::default() };
    with(|a| a.tab_mut().buf.message.clear()).unwrap();
    route_message(h, &f6, |_| panic!("translated Alt+F6"), |m| {
        assert_eq!(handle(h, m.message, m.wParam, m.lParam), Some(0));
    });
    assert_eq!(with(|a| !a.tab().buf.message.is_empty()), Some(true));
    hold(&[]);
    let alt_up = || handle(h, WM_SYSKEYUP, WPARAM(VK_MENU.0 as usize), LPARAM(0));
    assert_eq!(alt_up(), Some(0));
    assert_eq!(alt_up(), None);
    hold(&[VK_MENU, VK_LMENU]);
    assert_eq!(handle(h, WM_SYSKEYDOWN, WPARAM(VK_F4.0 as usize), LPARAM(1 << 29)), None);
    assert_eq!(handle(h, WM_SYSKEYDOWN, f6.wParam, f6.lParam), Some(0));
    handle(h, WM_KILLFOCUS, WPARAM(0), LPARAM(0));
    hold(&[]);
    assert_eq!(alt_up(), None);
}

// There is no periodic blink timer on this test window: the continuation
// itself must make progress even when Windows enters us with App borrowed.
fn exercise_queue(h: HWND) {
    let seen = Arc::new(Mutex::new(vec![]));
    let n = 2 * JOB_BATCH + 1;
    for i in 0..n {
        let results = seen.clone();
        post(move |a| {
            results.lock().unwrap().push(i);
            if i == 0 {
                post(move |_| results.lock().unwrap().push(n));
                // SAFETY: send one ordinary character to this test window.
                unsafe { PostMessageW(Some(a.hwnd), WM_CHAR, WPARAM(b'x' as usize), LPARAM(0)) }.unwrap();
                std::thread::sleep(JOB_TIME);
            }
        });
    }
    // SAFETY: h is this thread's test window. Dispatch only our messages.
    unsafe {
        let mut message = MSG::default();
        assert!(PeekMessageW(&mut message, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
        with(|_| DispatchMessageW(&message)).unwrap();
        assert!(seen.lock().unwrap().is_empty());
        assert!(!PeekMessageW(&mut message, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
        let start = Instant::now();
        let mut done = 0;
        let (mut typed, mut painted) = (false, false);
        while done < n + 1 {
            assert!(start.elapsed() < Duration::from_secs(10), "unfinished jobs: {done}");
            if !PeekMessageW(&mut message, Some(h), 0, 0, PM_REMOVE).as_bool() {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            DispatchMessageW(&message);
            if message.message == WM_CHAR {
                assert!(done > 0 && done < n);
                assert_eq!(with(|a| a.tab().buf.doc.snapshot().len()), Some(1));
                typed = true;
            }
            if message.message == WM_PAINT && done > 0 && done < n {
                painted = true;
            }
            if message.message != WM_APP && !(message.message == WM_TIMER && message.wParam.0 == JOB_TIMER) {
                continue;
            }
            let total = seen.lock().unwrap().len();
            if done == 0 {
                assert_eq!(total, 1);
            }
            assert!(total - done <= JOB_BATCH);
            done = total;
        }
        assert!(typed && painted);
    }
    assert_eq!(*seen.lock().unwrap(), (0..=n).collect::<Vec<_>>());
}

// Use real capture and its synchronous WM_CAPTURECHANGED notification.
// An unpaired release, even back on the original tab, must never close it.
fn exercise_capture(h: HWND) {
    let target = with(|a| {
        let id = a.id();
        a.new_tab();
        a.activate(id);
        a.size = (800, 600);
        a.lay_strip();
        id
    }).unwrap();
    let tab = LPARAM((8 << 16) | 8);
    let second = with(|a| {
        let (x, y, _) = a.strip.rect_of(a.tabs[1].id).unwrap();
        let pixel = |v: f32| ((v + 8.0) * a.dpi / 96.0) as isize;
        LPARAM(pixel(x) | (pixel(y) << 16))
    }).unwrap();
    let outside = LPARAM(-2);
    let send = |msg, at| {
        // SAFETY: coordinates, no pointers, sent only to this process's test window.
        unsafe { SendMessageW(h, msg, Some(WPARAM(0)), Some(at)) };
    };
    let capture = || unsafe { GetCapture() };
    let down = || {
        send(WM_MBUTTONDOWN, tab);
        assert_eq!(capture(), h);
        assert_eq!(with(|a| a.strip.middle.held()), Some(Some(target)));
    };
    let kept = || {
        assert!(capture().is_invalid());
        with(|a| {
            assert!(a.strip.middle.held().is_none() && a.selecting.is_none());
            assert_eq!(a.id(), target);
            assert_eq!(a.tabs.len(), 2);
        }).unwrap();
    };

    down();
    send(WM_MBUTTONUP, second);
    kept();
    down();
    send(WM_MBUTTONUP, outside);
    send(WM_MBUTTONUP, tab);
    kept();
    down();
    // SAFETY: release the test window's own capture without a button-up.
    unsafe { ReleaseCapture().unwrap() };
    send(WM_MBUTTONUP, tab);
    kept();
    for m in [WM_CANCELMODE, WM_KILLFOCUS] {
        down();
        send(m, LPARAM(0));
        send(WM_MBUTTONUP, tab);
        kept();
    }

    // A lost text selection and an unrelated middle release cannot
    // release another window's capture or resume the selection.
    let (other, _window) = crate::gfx::owned_test_window(64, 64);
    with(|a| {
        a.selecting = Some(a.id());
        // SetCapture synchronously reenters while App is borrowed.
        unsafe {
            SetCapture(h);
            SetCapture(other);
        }
    }).unwrap();
    assert_eq!(capture(), other);
    send(WM_MBUTTONUP, tab);
    send(WM_LBUTTONUP, tab);
    assert_eq!(capture(), other);
    unsafe { ReleaseCapture().unwrap() };
    kept();

    down();
    send(WM_MBUTTONUP, tab);
    assert!(capture().is_invalid());
    assert_eq!(with(|a| a.tabs.len() == 1 && a.at(target).is_none()), Some(true));
}

fn exercise_menus(h: HWND) {
    let menu = commands::recent_menu().unwrap();
    let state = |id| unsafe { GetMenuState(menu.raw(), id, MF_BYCOMMAND) };
    commands::about_to_show(menu.raw());
    assert_ne!(state(120) & MF_GRAYED.0, 0);
    assert_eq!(state(122) & MF_CHECKED.0, 0);
    let path = PathBuf::from(r"C:\FastEdit-test\a&b.txt");
    with(|a| a.recent_files.add(&path)).unwrap();
    commands::about_to_show(menu.raw());
    assert_eq!(state(120) & MF_GRAYED.0, 0);
    assert_eq!(unsafe { GetMenuItemID(menu.raw(), 0) }, 1001);
    assert_eq!(with(|a| a.recent_shown.clone()), Some(vec![path]));
    let mut text = [0u16; 128];
    let n = unsafe { GetMenuStringW(menu.raw(), 1001, Some(&mut text), MF_BYCOMMAND) };
    assert!(String::from_utf16_lossy(&text[..n as usize]).contains("a&&b.txt"));
    // Overflow by one. Inspect native item IDs, menu accelerators, and the
    // snapshot used by the command after the menu has been displayed.
    let limit = fastedit_core::shelf::RECENT;
    let names = (1..=limit).map(|i| PathBuf::from(format!(r"C:\FastEdit-test\file-{i}.txt"))).collect::<Vec<_>>();
    with(|a| {
        for path in &names {
            a.recent_files.add(path);
        }
    }).unwrap();
    commands::about_to_show(menu.raw());
    assert_eq!(unsafe { GetMenuItemCount(Some(menu.raw())) } as usize, limit + 4);
    let shown = with(|a| a.recent_shown.clone()).unwrap();
    assert_eq!(shown, names.iter().rev().cloned().collect::<Vec<_>>());
    for (i, path) in shown.iter().enumerate() {
        let id = unsafe { GetMenuItemID(menu.raw(), i as i32) };
        assert_eq!(id, 1001 + i as u32);
        assert_eq!(state(id) & MF_GRAYED.0, 0);
        let n = unsafe { GetMenuStringW(menu.raw(), id, Some(&mut text), MF_BYCOMMAND) };
        assert_eq!(String::from_utf16_lossy(&text[..n as usize]), format!("&{} {}", (i + 1) % 10, path.display()));
    }
    with(|a| a.recent_files.set_on(false)).unwrap();
    commands::about_to_show(menu.raw());
    assert_ne!(state(122) & MF_CHECKED.0, 0);
    assert_eq!(state(1001), u32::MAX);
    assert_eq!(with(|a| a.recent_shown.is_empty()), Some(true));

    // A tab changed while the menu was tracking. The original target is now disabled.
    let target = with(|a| a.id()).unwrap();
    assert_eq!(handle(h, WM_ENTERMENULOOP, WPARAM(0), LPARAM(0)), None);
    with(|a| {
        a.tab_mut().buf.fixed = Some("test");
        a.new_tab();
        assert_ne!(a.id(), target);
    }).unwrap();
    // SAFETY: the isolated window is owned by this thread.
    assert!(unsafe { ValidateRect(Some(h), None) }.as_bool());
    assert!(!unsafe { GetUpdateRect(h, None, false) }.as_bool());
    assert_eq!(handle(h, WM_COMMAND, WPARAM(157), LPARAM(0)), Some(0));
    assert_eq!(with(|a| (a.id(), a.tab().buf.read_only)), Some((target, false)));
    assert!(unsafe { GetUpdateRect(h, None, false) }.as_bool());
    let disabled = commands::Command {
        run: |_| panic!("a disabled command ran"),
        ..*commands::by_name("readonly.toggle").unwrap()
    };
    commands::invoke_on(h, &disabled, Some(target));

    // A fresh enabled tab must not receive the command after the original
    // target was closed while the native menu tracked the pointer.
    let (survivor, gone) = with(|a| {
        a.new_tab();
        let survivor = a.id();
        a.new_tab();
        (survivor, a.id())
    }).unwrap();
    // SAFETY: menu messages carry no pointers, sent to this owned window.
    unsafe { SendMessageW(h, WM_ENTERMENULOOP, Some(WPARAM(0)), Some(LPARAM(0))) };
    assert_eq!(MENU_ON.get(), Some(gone));
    with(|a| {
        a.close_tab(gone);
        a.activate(survivor);
        assert!(a.at(gone).is_none() && a.tab().buf.fixed.is_none() && !a.tab().buf.read_only);
    }).unwrap();
    unsafe { SendMessageW(h, WM_COMMAND, Some(WPARAM(157)), Some(LPARAM(0))) };
    assert!(MENU_ON.get().is_none());
    assert_eq!(with(|a| (a.id(), a.tab().buf.read_only)), Some((survivor, false)));
}

fn exercise_dialogs(h: HWND) {
    let dispatch_wake = || {
        let mut m = MSG::default();
        // SAFETY: dispatch only wake-ups addressed to this thread's test window.
        unsafe {
            assert!(PeekMessageW(&mut m, Some(h), WM_APP, WM_APP, PM_REMOVE).as_bool());
            assert_eq!(m.message, WM_APP);
            DispatchMessageW(&m);
        }
    };
    assert!(!dialog_open());
    let mut asked = false;
    file_question(h, |_, _, _| {
        asked = true;
        assert!(dialog_open());
        file_question(h, |_, _, _| -> Option<()> { panic!("nested prompt") }, |_, _| panic!("nested answer"));
        assert!(pick_files(h).is_empty());
        session_file(h, false);
        session_file(h, true);
        destination(h, false);
        attribute(h);
        assert_eq!(message(h, "busy", MB_OK), IDCANCEL);

        // A background job still runs inside the nested pump. Its requests and
        // questions must wait until the user has answered the original dialog.
        post(|a| {
            a.front_requested = true;
            // Stale when not quitting, so presenting it later needs no real message box.
            a.ask(a.id(), Ask::SessionError("stale".into()));
        });
        dispatch_wake();
        assert!(dialog_open());
        assert_eq!(with(|a| (a.front_requested, a.modals.len())), Some((true, 1)));
        None::<()>
    }, |_, _| panic!("cancelled prompt"));
    assert!(asked && !dialog_open());
    dispatch_wake();
    assert_eq!(with(|a| (a.front_requested, a.modals.len())), Some((false, 0)));
    assert!(!dialog_open());

    let mut answered = false;
    file_question(h, |_, _, _| Some(42), |_, answer| {
        assert!(!dialog_open());
        assert_eq!(answer, 42);
        answered = true;
    });
    assert!(answered && !dialog_open());
}

fn exercise_conversion_commands(h: HWND) {
    use fastedit_core::{Access, Document, Enc, Snapshot, Source};
    let tab = with(|a| {
        a.add_tab();
        let src = Source::from_bytes(vec![0xa3, 0xe1], Enc::Big5);
        a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Big5)), src);
        a.id()
    }).unwrap();
    let invoke = |name| commands::invoke(h, commands::by_name(name).unwrap());
    let check = || with(|a| {
        let b = &a.tab().buf;
        assert!(b.converting() && !b.read_only && !b.doc.dirty());
        assert_eq!(b.doc.snapshot().read(0, 2, Access::Block).unwrap(), [0xa3, 0xe1]);
    }).unwrap();
    invoke("encoding.convert_utf16be");
    invoke("readonly.toggle");
    check();
    let warning = with(|a| {
        run_posted(a, |a| !a.modals.is_empty());
        let Ask::Conversion(warning) = a.modals.pop_front().unwrap().ask else { panic!("expected a Big5 warning") };
        warning
    }).unwrap();
    invoke("readonly.all");
    check();
    with(|a| {
        assert!(a.tabs[1].buf.read_only, "other tabs remain eligible");
        a.confirm_conversion(tab, *warning, false);
        assert!(!a.tab().buf.converting() && !a.tab().buf.doc.dirty());
    }).unwrap();
}

#[test]
fn a_worker_panic_ends_the_process_after_reporting() {
    const NAME: &str = "window::requests_test::a_worker_panic_ends_the_process_after_reporting";
    const MARKER: &str = "reported while refusing input";
    let args = ["--exact", NAME, "--test-threads=1", "--nocapture"];
    if std::env::args_os().skip(1).eq(args) && std::env::var_os("FASTEDIT_WORKER_PANIC_TEST").is_some_and(|value| value == NAME) {
        use std::io::Write;
        use windows::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_NOGPFAULTERRORBOX};
        // SAFETY: suppress crash UI in this dedicated child only.
        unsafe { SetErrorMode(SEM_NOGPFAULTERRORBOX) };
        std::panic::set_hook(Box::new(|_| terminate_after_panic(|| {
            if ENDING.load(Ordering::Relaxed) {
                let mut out = std::io::stdout().lock();
                let _ = writeln!(out, "{MARKER}");
                let _ = out.flush();
            }
        })));
        let _ = std::thread::spawn(|| panic!("isolated worker")).join();
        return;
    }
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(args)
        .env("FASTEDIT_WORKER_PANIC_TEST", NAME)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .spawn().unwrap();
    let (status, output) = window_result(&mut child, Duration::from_secs(10)).unwrap();
    assert!(!status.success() && String::from_utf8_lossy(&output).contains(MARKER));
}

// Use a save-in-progress to observe a successful quit request without
// destroying the isolated window or showing any real dialogs.
fn exercise_close_composition(h: HWND) {
    fn end(h: HWND) {
        assert_eq!(handle(h, WM_IME_ENDCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    }
    let start = || {
        APP.set(Some(App::new(h, 96.0).unwrap()));
        with(|a| a.tab_mut().buf.pretend_writing(None)).unwrap();
        assert_eq!(handle(h, WM_IME_STARTCOMPOSITION, WPARAM(0), LPARAM(0)), Some(0));
    };
    let close = || assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
    let waiting = || with(|a| a.closing_after_save()).unwrap();
    let comp = || with(|a| a.tab().view.comp.clone()).unwrap();

    start();
    TEST_IME.set(Some(end));
    TEST_CANCEL.set(Some(end));
    TEST_DISCARD.set(Some(|_| panic!("known empty END needs no prompt")));
    close();
    assert!(waiting() && comp().is_none());

    start();
    // A failed read looks empty but does not prove an empty composition.
    with(|a| apply_composition(a, GCS_COMPSTR.0, None, None)).unwrap();
    TEST_DISCARD.set(Some(|_| false));
    close();
    assert!(!waiting() && comp().is_some());
    end(h);
    assert!(comp().is_some());
    TEST_DISCARD.set(Some(|_| true));
    close();
    assert!(waiting() && comp().is_none());

    start();
    // No answer is not a normal END, even for a placeholder.
    TEST_IME.set(Some(|_| {}));
    TEST_DISCARD.set(Some(|_| false));
    close();
    end(h);
    assert!(!waiting() && comp().is_some());
    TEST_DISCARD.set(Some(|_| true));
    close();
    assert!(waiting() && comp().is_none());

    start();
    let pending = (vec![0x3105], 1);
    with(|a| a.tab_mut().view.comp = Some(pending.clone())).unwrap();
    TEST_IME.set(Some(|_| {}));
    TEST_DISCARD.set(Some(|_| false));
    close();
    end(h);
    assert!(!waiting() && comp() == Some(pending.clone()));

    // No implicit cancellation even if the IME sends a zero-flag message.
    TEST_IME.set(Some(|h| {
        with(|a| apply_composition(a, 0, None, None)).unwrap();
        end(h);
    }));
    close();
    assert!(!waiting() && comp() == Some(pending.clone()));

    TEST_IME.set(Some(|_| {}));
    TEST_DISCARD.set(Some(|h| {
        // Even a matching "yes" is stale if input changed during the dialog.
        assert_eq!(handle(h, WM_CLOSE, WPARAM(0), LPARAM(0)), Some(0));
        assert_eq!(handle(h, WM_CHAR, WPARAM(b'z' as usize), LPARAM(0)), Some(0));
        true
    }));
    close();
    assert!(!waiting() && comp() == Some(pending.clone()));
    assert_eq!(with(|a| a.tab().buf.doc.snapshot().len()), Some(1));

    TEST_DISCARD.set(Some(|_| {
        with(|a| apply_composition(a, GCS_COMPSTR.0, None, Some((vec![0x3105], 1)))).unwrap();
        true
    }));
    close();
    assert!(!waiting() && comp() == Some(pending.clone()));

    // Even a failed read during the question invalidates its answer.
    TEST_DISCARD.set(Some(|_| {
        with(|a| apply_composition(a, GCS_COMPSTR.0, None, None)).unwrap();
        true
    }));
    close();
    assert!(!waiting() && comp() == Some(pending.clone()));

    TEST_DISCARD.set(Some(|_| {
        with(|a| a.tab_mut().buf.token += 1).unwrap();
        true
    }));
    close();
    assert!(!waiting() && comp() == Some(pending.clone()));

    TEST_DISCARD.set(Some(|_| {
        with(|a| a.tab_mut().view.queue.push_back(Cmd::Insert("z".into(), EditKind::Typing))).unwrap();
        true
    }));
    close();
    assert!(!waiting() && comp() == Some(pending));
    with(|a| a.pump()).unwrap();
    assert_eq!(with(|a| a.tab().buf.doc.snapshot().len()), Some(2));

    TEST_DISCARD.set(Some(|_| true));
    TEST_CANCEL.set(Some(|_| {
        assert!(COMPLETION.get() == Completion::Cancelling);
        with(|a| apply_composition(a, GCS_COMPSTR.0, None, Some((vec![0x3106], 1)))).unwrap();
    }));
    close();
    assert!(!waiting() && comp() == Some((vec![0x3106], 1)));
    TEST_CANCEL.set(Some(end));
    TEST_CANCEL_FAILED.set(true);
    close();
    TEST_CANCEL_FAILED.set(false);
    assert!(!waiting() && comp() == Some((vec![0x3106], 1)));
    assert!(with(|a| a.tab().buf.message.contains("無法取消")).unwrap());
    close();
    assert!(waiting() && comp().is_none());
    TEST_DISCARD.set(None);
    TEST_CANCEL.set(None);
    TEST_IME.set(None);
}
