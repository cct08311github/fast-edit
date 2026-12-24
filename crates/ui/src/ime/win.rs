//! The calls to Windows: the input context and the messages.
use super::{Event, Finish, Ime};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::UI::Input::Ime::{self as imm, *};
use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, SetCaretPos, WM_DPICHANGED, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_SETCONTEXT,
    WM_IME_STARTCOMPOSITION, WM_INPUTLANGCHANGE, WM_MOVE, WM_SETFOCUS,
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
    /// `WM_IME_ENDCOMPOSITION`. `None` for every other message, which is the caller's;
    /// give it those too: after `WM_SETFOCUS`, `WM_INPUTLANGCHANGE`, `WM_DPICHANGED` and
    /// `WM_MOVE` the next [`Ime::place`] tells the input method again.
    ///
    /// The composition window of the system is turned off and the candidate window kept,
    /// so the caller draws the composed text.
    pub fn message(&self, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<Reply> {
        let mut reply = Reply::default();
        match message {
            WM_SETFOCUS | WM_INPUTLANGCHANGE | WM_DPICHANGED | WM_MOVE => {
                self.placed.set(None);
                return None;
            }
            WM_IME_SETCONTEXT => {
                let lparam = LPARAM(lparam.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as isize));
                // SAFETY: the arguments received, with one flag taken out.
                reply.result = unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }.0;
            }
            WM_IME_STARTCOMPOSITION => reply.events.extend(self.start_message()),
            WM_IME_COMPOSITION => {
                let context = Context::of(hwnd);
                let get = |what, buffer: Option<&mut [u8]>| context.as_ref().map_or(-1, |c| c.read(what, buffer));
                reply.events = self.composition(lparam.0 as u32, get);
            }
            WM_IME_ENDCOMPOSITION => reply.events.extend(self.end_message()),
            _ => return None,
        }
        Some(reply)
    }

    /// Has the input method commit what is being composed.
    ///
    /// The input method answers with messages to the window *during this call*, and
    /// their events come out of [`Ime::message`] as usual. So hold no borrow that the
    /// window procedure needs to apply them, or the text is lost. Afterwards, drop the
    /// composed text still shown if [`Ime::composing`] is false: an input method that
    /// did not answer sends no event. Do not insert it, as its result may yet come.
    pub fn commit(&self, hwnd: HWND) -> Finish {
        self.finish(hwnd, CPS_COMPLETE)
    }

    /// Like [`Ime::commit`], throwing the composed text away.
    pub fn cancel(&self, hwnd: HWND) -> Finish {
        self.finish(hwnd, CPS_CANCEL)
    }

    fn finish(&self, hwnd: HWND, how: NOTIFY_IME_INDEX) -> Finish {
        self.settle(|| {
            if let Some(c) = Context::of(hwnd) {
                // SAFETY: a live context.
                let _ = unsafe { ImmNotifyIME(c.1, NI_COMPOSITIONSTR, how, 0) };
            }
        })
    }

    /// Turns input methods off for the whole window, as while a password field has the
    /// keyboard, cancelling what is being composed; what is typed then comes as
    /// `WM_CHAR`. True if the window now has no input context. Drop any composed text
    /// still shown, and [`Ime::enable`] when the keyboard leaves the field. See the
    /// module documentation for what this does not cover.
    #[must_use]
    pub fn disable(&self, hwnd: HWND) -> bool {
        // The context goes, whatever comes of this.
        let _ = self.cancel(hwnd);
        self.composing.set(false);
        // SAFETY: a null context only removes the association; the default context
        // belongs to the system and is not destroyed.
        unsafe { ImmAssociateContext(hwnd, HIMC::default()) };
        Context::of(hwnd).is_none()
    }

    /// Gives the window its default input context again. True if the window now has
    /// an input context.
    #[must_use]
    pub fn enable(&self, hwnd: HWND) -> bool {
        self.placed.set(None);
        // SAFETY: the context argument is ignored with this flag.
        let _ = unsafe { ImmAssociateContextEx(hwnd, HIMC::default(), IACE_DEFAULT) };
        Context::of(hwnd).is_some()
    }

    /// Tells the input method where typing happens: `caret` is the caret's rectangle,
    /// or its whole line's height at the caret, and the candidate window opens below it
    /// without covering it. Call it after every drawing; it does nothing unless the
    /// window has the keyboard focus, or if the rectangle is the one told last.
    ///
    /// The rectangle is in client pixels, the unit of the window's mouse messages. The
    /// process should be DPI aware (per monitor, version 2), or Windows scales
    /// positions; convert DIPs with the window's DPI / 96.
    ///
    /// Some input methods follow the system caret instead, which this moves too. It
    /// only exists if the window made one with `CreateCaret` on `WM_SETFOCUS`; it need
    /// not show.
    pub fn place(&self, hwnd: HWND, caret: RECT) {
        // The caret and the context's positions are shared by the thread's windows.
        // SAFETY: no pointers.
        if unsafe { GetFocus() } != hwnd {
            return;
        }
        let now = [caret.left, caret.top, caret.right, caret.bottom];
        if self.placed.replace(Some(now)) == Some(now) {
            return;
        }
        // SAFETY: fails harmlessly without a caret.
        let _ = unsafe { SetCaretPos(caret.left, caret.top) };
        let Some(c) = Context::of(hwnd) else { return };
        let at = POINT { x: caret.left, y: caret.top };
        let form = COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: at, rcArea: RECT::default() };
        let candidate = CANDIDATEFORM {
            dwIndex: 0,
            dwStyle: CFS_EXCLUDE,
            ptCurrentPos: POINT { x: caret.left, y: caret.bottom },
            rcArea: caret,
        };
        // SAFETY: a live context, and structures that outlive the calls.
        unsafe {
            let _ = ImmSetCompositionWindow(c.1, &form);
            let _ = ImmSetCandidateWindow(c.1, &candidate);
        }
    }
}
