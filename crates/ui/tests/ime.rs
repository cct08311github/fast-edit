//! Input method messages through a real, hidden window. Build machines have no input
//! method, so no text is composed here; the message orders are tested in the crate.
#![cfg(windows)]
use fast_ui::ime::{place, Event, Ime};
use std::cell::RefCell;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::Ime::{ImmAssociateContext, HIMC};
use windows::Win32::UI::WindowsAndMessaging::*;

thread_local! {
    static IME: Ime = const { Ime::new() };
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(vec![]) };
    static TYPED: RefCell<u32> = const { RefCell::new(0) };
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if let Some(reply) = IME.with(|i| i.message(hwnd, message, wparam, lparam)) {
        EVENTS.with(|e| e.borrow_mut().extend(reply.events));
        return LRESULT(reply.result);
    }
    if matches!(message, WM_CHAR | WM_IME_CHAR) {
        TYPED.with(|t| *t.borrow_mut() += 1);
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

/// Every message and call, with the window as it is and then with no input context.
#[test]
fn messages_are_dispatched_with_and_without_a_context() {
    let hwnd = window();
    for without in [false, true] {
        if without {
            // SAFETY: takes the context away from a window of this thread.
            unsafe { ImmAssociateContext(hwnd, HIMC::default()) };
        }
        assert!(IME.with(|i| i.message(hwnd, WM_PAINT, WPARAM(0), LPARAM(0)).is_none()));
        send(hwnd, WM_IME_SETCONTEXT, -1);
        place(hwnd, 10, 20, RECT { left: 10, top: 20, right: 12, bottom: 40 });
        // Nothing to end.
        IME.with(|i| i.end(hwnd, true));
        assert_eq!(taken(), []);

        send(hwnd, WM_IME_STARTCOMPOSITION, 0);
        assert!(IME.with(Ime::composing));
        IME.with(|i| i.end(hwnd, true));
        IME.with(|i| i.end(hwnd, false));
        send(hwnd, WM_IME_ENDCOMPOSITION, 0);
        assert_eq!(taken(), [Event::Started, Event::Cancelled]);

        // Flags for a result and a composition that are not there.
        send(hwnd, WM_IME_COMPOSITION, 0x0898);
        assert_eq!(taken(), []);
        send(hwnd, WM_IME_STARTCOMPOSITION, 0);
        send(hwnd, WM_IME_COMPOSITION, 0);
        assert_eq!(taken(), [Event::Started, Event::Cancelled]);
        assert!(!IME.with(Ime::composing));
    }
    // Windows made no characters of the messages handled.
    let mut message = MSG::default();
    // SAFETY: the queue of this thread.
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            DispatchMessageW(&message);
        }
        DestroyWindow(hwnd).unwrap();
    }
    assert_eq!(TYPED.with(|t| *t.borrow()), 0);
}
