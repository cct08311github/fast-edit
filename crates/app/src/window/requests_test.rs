use super::*;
use crate::instance::Listener;
use fast_protocol::{Action, Code, Receiver};

const CLASS: PCWSTR = w!("FastEditShowRequestTest");

// Exercise the real handlers, including messages sent inside SW_RESTORE.
// Leave painting to Windows: a complete editor frame would start tidy_once.
extern "system" fn test_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match m {
        WM_APP | WM_SIZE | WM_SETFOCUS | WM_KILLFOCUS => wndproc(h, m, w, l),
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
fn show_restores_the_minimized_window_and_updates_the_editor() {
    let _one = posted_alone();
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
        let minimized = with(|a| a.size).unwrap();

        MAIN.store(h.0 as isize, Ordering::Relaxed);
        assert_eq!(Listener.take(Action::Show {}).code, Code::TAKEN);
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
    }
}
