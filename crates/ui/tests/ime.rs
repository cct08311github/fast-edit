//! Input method messages and calls through a real, hidden window. Build machines have
//! no input method, so no text is composed here; the message orders are tested in the
//! crate.
#![cfg(windows)]
use fast_ui::ime::{Event, Finish, Ime};
use std::cell::RefCell;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{ImmGetContext, ImmReleaseContext};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetFocus, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    static IME: Ime = const { Ime::new() };
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(vec![]) };
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(reply) = IME.with(|i| i.message(hwnd, message, wparam, lparam)) {
        EVENTS.with(|e| e.borrow_mut().extend(reply.events));
        return LRESULT(reply.result);
    }
    // SAFETY: the arguments are the ones received.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn window() -> HWND {
    // SAFETY: plain window setup with static strings.
    unsafe {
        let instance = HINSTANCE::from(GetModuleHandleW(None).unwrap());
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            lpszClassName: w!("fast-ui-ime-test"),
            ..Default::default()
        };
        // Fails harmlessly when another test registered it.
        RegisterClassW(&class);
        let (style, at) = (WS_OVERLAPPED, CW_USEDEFAULT);
        let name = class.lpszClassName;
        CreateWindowExW(Default::default(), name, None, style, at, at, 200, 100, None, None, Some(instance), None)
            .unwrap()
    }
}

fn send(hwnd: HWND, message: u32, lparam: isize) {
    // SAFETY: a window of this thread.
    unsafe { SendMessageW(hwnd, message, Some(WPARAM(1)), Some(LPARAM(lparam))) };
}

fn taken() -> Vec<Event> {
    EVENTS.with(|e| e.take())
}

fn has_context(hwnd: HWND) -> bool {
    // SAFETY: a window of this thread; what is got is released.
    unsafe {
        let c = ImmGetContext(hwnd);
        let has = !c.is_invalid();
        if has {
            let _ = ImmReleaseContext(hwnd, c);
        }
        has
    }
}

/// Every message and call, with the window as it is and then with input methods off.
#[test]
fn messages_are_dispatched_with_and_without_a_context() {
    let hwnd = window();
    let at_first = has_context(hwnd);
    for off in [false, true] {
        if off {
            send(hwnd, WM_IME_STARTCOMPOSITION, 0);
            assert!(IME.with(|i| i.disable(hwnd)));
            assert!(!has_context(hwnd));
            assert!(!IME.with(Ime::composing));
            taken();
        }
        assert!(IME.with(|i| i.message(hwnd, WM_PAINT, WPARAM(0), LPARAM(0)).is_none()));
        send(hwnd, WM_IME_SETCONTEXT, -1);
        // Nothing to finish.
        assert_eq!(IME.with(|i| i.commit(hwnd)), Finish::Ended);
        assert_eq!(IME.with(|i| i.cancel(hwnd)), Finish::Ended);
        assert_eq!(taken(), []);

        send(hwnd, WM_IME_STARTCOMPOSITION, 0);
        assert!(IME.with(Ime::composing));
        // With no input method, composing is over all the same.
        assert_ne!(IME.with(|i| i.commit(hwnd)), Finish::StillComposing);
        assert!(!IME.with(Ime::composing));
        send(hwnd, WM_IME_ENDCOMPOSITION, 0);
        assert_eq!(taken().first(), Some(&Event::Started));

        // Flags for a result and a composition that are not there.
        send(hwnd, WM_IME_COMPOSITION, 0x0898);
        assert_eq!(taken(), []);
        send(hwnd, WM_IME_STARTCOMPOSITION, 0);
        send(hwnd, WM_IME_COMPOSITION, 0);
        assert_eq!(taken(), [Event::Started, Event::Cancelled]);
    }
    let enabled = IME.with(|i| i.enable(hwnd));
    assert_eq!(enabled, has_context(hwnd));
    assert_eq!(enabled, at_first);
    // SAFETY: a window of this thread.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn the_caret_is_told_only_with_the_focus_and_when_it_moves() {
    let hwnd = window();
    let caret = || {
        let mut at = POINT::default();
        // SAFETY: `at` outlives the call.
        unsafe { GetCaretPos(&mut at) }.unwrap();
        (at.x, at.y)
    };
    let elsewhere = || {
        // SAFETY: the caret of this thread.
        unsafe { SetCaretPos(1, 1) }.unwrap();
    };
    let place = || IME.with(|i| i.place(hwnd, RECT { left: 10, top: 20, right: 12, bottom: 40 }));
    // SAFETY: windows and the caret of this thread.
    unsafe {
        CreateCaret(hwnd, None, 1, 20).unwrap();
        let _ = SetFocus(None);
        elsewhere();
        place();
        assert_eq!(caret(), (1, 1));

        let _ = SetFocus(Some(hwnd));
        assert_eq!(GetFocus(), hwnd);
        place();
        assert_eq!(caret(), (10, 20));
        // The same rectangle is not told again,
        elsewhere();
        place();
        assert_eq!(caret(), (1, 1));
        // until composing starts
        send(hwnd, WM_IME_STARTCOMPOSITION, 0);
        place();
        assert_eq!(caret(), (10, 20));
        // or the window moves or the input language or DPI changes,
        for message in [WM_MOVE, WM_INPUTLANGCHANGE, WM_DPICHANGED] {
            elsewhere();
            // Not passed to the system, which would read a rectangle for some.
            assert!(IME.with(|i| i.message(hwnd, message, WPARAM(0), LPARAM(0)).is_none()));
            place();
            assert_eq!(caret(), (10, 20));
        }
        // or the focus comes back.
        let _ = SetFocus(None);
        let _ = SetFocus(Some(hwnd));
        elsewhere();
        place();
        assert_eq!(caret(), (10, 20));
        DestroyCaret().unwrap();
        DestroyWindow(hwnd).unwrap();
    }
}
