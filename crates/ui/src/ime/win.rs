//! The calls to Windows: the input context and the messages.
use super::{Event, Ime};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::Ime::{self as imm, *};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, SetCaretPos, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION,
};

const _: () = assert!(
    super::GCS_COMPSTR == imm::GCS_COMPSTR.0
        && super::GCS_COMPATTR == imm::GCS_COMPATTR.0
        && super::GCS_CURSORPOS == imm::GCS_CURSORPOS.0
        && super::GCS_RESULTSTR == imm::GCS_RESULTSTR.0
);

/// The answer to an input method message.
#[derive(Debug, Default)]
pub struct Reply {
    /// What the window procedure has to return.
    pub result: isize,
    /// What happened, in order; often nothing.
    pub events: Vec<Event>,
}

/// A window's input context, released when dropped.
struct Context(HWND, HIMC);

impl Context {
    /// `None` if the window has none.
    fn of(hwnd: HWND) -> Option<Context> {
        // SAFETY: a stale window only makes this return null.
        let himc = unsafe { ImmGetContext(hwnd) };
        (!himc.is_invalid()).then_some(Context(hwnd, himc))
    }

    /// See [`Ime::composition`].
    fn read(&self, what: u32, buffer: Option<&mut [u8]>) -> i32 {
        let (at, length) = match buffer {
            Some(b) => (Some(b.as_mut_ptr().cast()), b.len() as u32),
            None => (None, 0),
        };
        // SAFETY: `at` points to `length` writable bytes, or is null with no length.
        unsafe { ImmGetCompositionStringW(self.1, IME_COMPOSITION_STRING(what), at, length) }
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: the context got for this window, released once.
        let _ = unsafe { ImmReleaseContext(self.0, self.1) };
    }
}

impl Ime {
    /// Handles `WM_IME_SETCONTEXT`, `WM_IME_STARTCOMPOSITION`, `WM_IME_COMPOSITION` and
    /// `WM_IME_ENDCOMPOSITION`. `None` for every other message, which is the caller's.
    ///
    /// The composition window of the system is turned off and the candidate window kept,
    /// so the caller draws the composed text.
    pub fn message(&self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Reply> {
        let mut reply = Reply::default();
        match message {
            WM_IME_SETCONTEXT => {
                let lparam = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                // SAFETY: the arguments received, with one flag taken out.
                reply.result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }.0;
            }
            WM_IME_STARTCOMPOSITION => reply.events.extend(self.start()),
            WM_IME_COMPOSITION => {
                let context = Context::of(hwnd);
                let get = |what, buffer: Option<&mut [u8]>| context.as_ref().map_or(-1, |c| c.read(what, buffer));
                reply.events = self.composition(lparam.0 as u32, get);
            }
            WM_IME_ENDCOMPOSITION => reply.events.extend(self.ended()),
            _ => return None,
        }
        Some(reply)
    }

    /// Asks the input method to commit (`commit`) or cancel what is being composed, as
    /// before the caret moves, the document changes or the window closes. Does nothing
    /// if nothing is.
    ///
    /// The input method answers with messages to the window *during this call*, and
    /// their events come out of [`Ime::message`] as usual. So hold no borrow that the
    /// window procedure needs to apply them, or the text is lost.
    pub fn end(&self, hwnd: HWND, commit: bool) {
        if !self.composing() {
            return;
        }
        if let Some(c) = Context::of(hwnd) {
            let how = if commit { CPS_COMPLETE } else { CPS_CANCEL };
            // SAFETY: a live context.
            let _ = unsafe { ImmNotifyIME(c.1, NI_COMPOSITIONSTR, how, 0) };
        }
    }
}

/// Tells the input method where typing happens: the caret at `x`, `y`, and a rectangle
/// the candidate window must not cover, usually the caret's line, below which it opens.
/// Call it whenever the caret has moved, also while composing.
///
/// All are physical pixels of the window's client area. The process must be DPI aware
/// (per monitor, version 2), or Windows scales the positions; convert DIPs with the
/// window's DPI / 96.
///
/// Some input methods follow the system caret instead, which this moves too. It only
/// exists if the window made one with `CreateCaret` on `WM_SETFOCUS`; it need not show.
pub fn place(hwnd: HWND, x: i32, y: i32, exclude: RECT) {
    // SAFETY: fails harmlessly without a caret.
    let _ = unsafe { SetCaretPos(x, y) };
    let Some(c) = Context::of(hwnd) else { return };
    let form = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: POINT { x, y }, rcArea: RECT::default() };
    let candidate = CANDIDATEFORM {
        dwIndex: 0,
        dwStyle: CFS_EXCLUDE,
        ptCurrentPos: POINT { x, y: exclude.bottom },
        rcArea: exclude,
    };
    // SAFETY: a live context, and structures that outlive the calls.
    unsafe {
        let _ = ImmSetCompositionWindow(c.1, &form);
        let _ = ImmSetCandidateWindow(c.1, &candidate);
    }
}
