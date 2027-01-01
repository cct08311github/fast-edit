//! The Win32 window: messages, menus, dialogs, input method and clipboard.
use crate::app::{App, Ask};
use crate::background;
use crate::commands;
use crate::card::Card;
use crate::edit::{editing_key, Cmd, Insertion};
use crate::files::wide;
use crate::mouse::{self, point, TIP_TIMER};
use crate::tab::After;
use crate::text::plain;
use crate::view::STATUS_H;
use fastedit_core::keys::{Chord, Mods};
use fastedit_core::EditKind;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::core::{s, w, BOOL, HRESULT, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress, LoadLibraryExW, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Memory::*;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::Controls::{TASKDIALOGCONFIG, TASKDIALOG_BUTTON, TDF_ALLOW_DIALOG_CANCELLATION, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Job = Box<dyn FnOnce(&mut App) + Send>;
// Accept early jobs before attach, none after detach (one window per process).
static JOBS: Mutex<Option<VecDeque<Job>>> = Mutex::new(Some(VecDeque::new()));
static MAIN: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static FIND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static FIND_FONT: RefCell<Option<FindFont>> = const { RefCell::new(None) };
    // The native control is also used for line numbers.
    static LAST_FIND: RefCell<String> = const { RefCell::new(String::new()) };
    // Replacing this invalidates queued work, even if App is already borrowed.
    static SIGN_OUT: RefCell<std::sync::Arc<()>> = RefCell::new(Default::default());
    /// The height of the tabs when the find box was last placed.
    static FIND_BELOW: Cell<i32> = const { Cell::new(0) };
    /// A high surrogate belongs only to the tab and document that received it.
    static HIGH: Cell<Option<(u64, u64, u16)>> = const { Cell::new(None) };
    #[cfg(feature = "bench")]
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The latest keyboard, mouse or wheel message.
    static INPUT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The latest keyboard message, or step of an input method.
    static KEY: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The tab the menu bar was opened over.
    static MENU_ON: Cell<Option<u64>> = const { Cell::new(None) };
    /// The right button cancelled a drag: its release must not open a menu.
    static QUIET_RIGHT: Cell<bool> = const { Cell::new(false) };
    /// A bound system key already consumed this Alt press.
    static ALT_COMMAND: Cell<bool> = const { Cell::new(false) };
    /// Latest values owned by this window, including nested driver callbacks.
    static PENDING_SIZE: Cell<Option<(u32, u32)>> = const { Cell::new(None) };
    static PENDING_DPI: Cell<Option<u32>> = const { Cell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
    /// A nested pump consumed a wake intended for the outer loop.
    static DEFERRED: Cell<bool> = const { Cell::new(false) };
    /// Whether the timer that waits for the graphics card runs.
    static CARD_WAIT: Cell<bool> = const { Cell::new(false) };
    static INTERNAL_PAINT: Cell<Option<HWND>> = const { Cell::new(None) };
}
const CARD_TIMER: usize = 2;
/// Runs while a question waits to be put.
const ASK_TIMER: usize = 4;
const JOB_TIMER: usize = 6;
const REDRAW_TIMER: usize = 7;
const JOB_BATCH: usize = 16;
const JOB_TIME: Duration = Duration::from_millis(3);

/// Set once a failure is about to end the program: nothing more is taken in,
/// for it would be lost.
static ENDING: AtomicBool = AtomicBool::new(false);

/// Whether a message carries something the person did: typed, clicked, chosen
/// or dropped.
fn is_input(m: u32) -> bool {
    matches!(
        m,
        WM_KEYFIRST..=WM_KEYLAST
            | WM_MOUSEFIRST..=WM_MOUSELAST
            | WM_NCLBUTTONDOWN..=WM_NCMBUTTONDBLCLK
            | WM_NCXBUTTONDOWN..=WM_NCXBUTTONDBLCLK
            | WM_IME_CHAR
            | WM_COMMAND
            | WM_SYSCOMMAND
            | WM_CLOSE
            | WM_DROPFILES
            | WM_CONTEXTMENU
            | WM_VSCROLL
            | WM_HSCROLL
    )
}

/// The input method must still be able to finish a composition, but what it
/// yields is not taken into the text.
fn is_composition(m: u32) -> bool {
    matches!(m, WM_IME_STARTCOMPOSITION | WM_IME_COMPOSITION | WM_IME_ENDCOMPOSITION)
}

fn note_input(m: u32) {
    if matches!(m, WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | WM_VSCROLL | WM_IME_COMPOSITION) {
        INPUT.set(Some(Instant::now()));
    }
    if matches!(m, WM_KEYFIRST..=WM_KEYLAST | WM_IME_COMPOSITION) {
        KEY.set(Some(Instant::now()));
    }
}

/// Whether a message means the person is working in the window again.
fn is_work(m: u32, w: WPARAM) -> bool {
    match m {
        // A modifier alone does nothing yet.
        WM_KEYDOWN | WM_SYSKEYDOWN => !matches!(VIRTUAL_KEY(w.0 as u16), VK_CONTROL | VK_SHIFT | VK_MENU),
        WM_CHAR => accepts_character(w),
        WM_IME_COMPOSITION | WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_MBUTTONDOWN => true,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL | WM_VSCROLL | WM_CONTEXTMENU | WM_DROPFILES | WM_ENTERMENULOOP => true,
        _ => false,
    }
}

fn accepts_character(w: WPARAM) -> bool {
    // Ctrl+H, Ctrl+I, Ctrl+M and Ctrl+Tab also arrive as these codes.
    // AltGr is Ctrl+Alt and can type. Other control codes are ignored.
    match w.0 {
        8 | 9 | 13 => unsafe { GetKeyState(VK_CONTROL.0 as i32) >= 0 || GetKeyState(VK_MENU.0 as i32) < 0 },
        32..=0xffff => w.0 != 127,
        _ => false,
    }
}

fn carry_on() {
    MENU_ON.set(None);
    with(|a| a.carry_on());
}

/// Remember only timers Windows has actually installed. A failed start
/// must be retried, but restarting a live timer postpones its next tick.
pub(crate) fn track_timer(running: &Cell<bool>, on: bool, start: impl FnOnce() -> bool, stop: impl FnOnce()) {
    if on && !running.get() {
        running.set(start());
    } else if !on && running.replace(false) {
        stop();
    }
}

/// Moves to the graphics card when it is ready and the person pauses.
fn card(h: HWND) {
    let quiet = INPUT.get().map_or(Duration::MAX, |t| t.elapsed());
    // Something holds the mouse: text being selected, or the scroll bar being dragged.
    let dragging = !unsafe { GetCapture() }.is_invalid();
    let Some((moved, waiting)) = with(|a| a.card_tick(quiet, dragging)) else { return };
    CARD_WAIT.with(|running| track_timer(running, waiting,
        || unsafe { SetTimer(Some(h), CARD_TIMER, 100, None) != 0 },
        || { let _ = unsafe { KillTimer(Some(h), CARD_TIMER) }; },
    ));
    if moved {
        #[cfg(feature = "bench")]
        let from = Instant::now();
        invalidate(h);
        let _ = unsafe { UpdateWindow(h) };
        #[cfg(feature = "bench")]
        with(|a| a.gfx.card.log.frame_ms = from.elapsed().as_secs_f64() * 1e3);
    }
}

fn wake() -> bool {
    let h = HWND(MAIN.load(Ordering::Relaxed) as _);
    // SAFETY: asynchronous wake-up only, no pointers in the message.
    !h.is_invalid() && unsafe { PostMessageW(Some(h), WM_APP, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Calls can arrive before the owner has a window. A nonempty queue
/// needs its initial wake even if nobody posts anything after startup.
fn attach(h: HWND) {
    MAIN.store(h.0 as isize, Ordering::Relaxed);
    if pending_jobs() {
        wake();
    }
}

fn pending_jobs() -> bool {
    JOBS.lock().unwrap().as_ref().is_some_and(|queue| !queue.is_empty())
}

#[cfg(test)]
pub(crate) fn failed_startup() {
    detach();
}

fn detach() {
    crate::instance::Listener::stop();
    MAIN.store(0, Ordering::Relaxed);
    // Disconnect pending replies before joining the server. Captured
    // resources may take locks or post more work as they drop.
    let abandoned = JOBS.lock().unwrap().take();
    drop(abandoned);
}

/// Runs `f` on the UI thread, then repaints. Wake once per burst.
pub fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    let _ = try_post(f);
}

/// True only if a live queue actually accepted the job.
pub(crate) fn try_post(f: impl FnOnce(&mut App) + Send + 'static) -> bool {
    let first = {
        let mut jobs = JOBS.lock().unwrap();
        let Some(queue) = jobs.as_mut() else { return false };
        queue.push_back(Box::new(f));
        queue.len() == 1
    };
    if first {
        wake();
    }
    true
}
/// For a test that waits for what other threads post: held from before it starts them,
/// so that no other such test takes its results away.
#[cfg(test)]
pub fn posted_alone() -> std::sync::MutexGuard<'static, ()> {
    static ONE: Mutex<()> = Mutex::new(());
    ONE.lock().unwrap_or_else(|e| e.into_inner())
}
/// Runs what has been posted on `a` until `done`, as the window's messages would.
#[cfg(test)]
#[track_caller]
pub fn run_posted(a: &mut App, done: impl Fn(&App) -> bool) {
    let end = Instant::now() + Duration::from_secs(20);
    while !done(a) {
        if Instant::now() >= end {
            stuck(a);
        }
        let job = JOBS.lock().unwrap().as_mut().and_then(VecDeque::pop_front);
        match job {
            Some(job) => job(a),
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    }
}
/// Runs queued input to its end, as the window does each time a page arrives.
#[cfg(test)]
#[track_caller]
pub fn pump_queued(a: &mut App) {
    let end = Instant::now() + Duration::from_secs(20);
    a.pump();
    while !a.tab().view.queue.is_empty() {
        if Instant::now() >= end {
            stuck(a);
        }
        std::thread::sleep(Duration::from_millis(5));
        a.pump();
    }
}
/// Says what a wait that ran out was looking at.
#[cfg(test)]
#[track_caller]
pub fn stuck(a: &App) -> ! {
    let b = &a.tab().buf;
    panic!(
        "nothing arrived: state {:?}, message {:?}, saving {}, restoring {}, comparing {}, wanted {:?}, modals {}, save all {}",
        b.state,
        b.message,
        b.writing(),
        b.restoring(),
        b.comparing(),
        b.wanted(),
        a.modals.len(),
        a.saves.is_some(),
    )
}
/// `None` while the app is busy, which only happens for messages Windows sends us
/// in the middle of our own calls.
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}
/// Only take work once App is available. Drop the lock before callbacks:
/// some post additional work or cause nested window messages.
fn job_slice(start: Instant) -> Option<bool> {
    with(|a| {
        for _ in 0..JOB_BATCH {
            let (job, last) = {
                let mut jobs = JOBS.lock().unwrap();
                let Some(pending) = jobs.as_mut() else { return false };
                let Some(job) = pending.pop_front() else { return false };
                (job, pending.is_empty())
            };
            job(a);
            // A producer seeing the empty queue posts its own wake.
            if last {
                return false;
            }
            if start.elapsed() >= JOB_TIME {
                break;
            }
        }
        true
    })
}

fn jobs(h: HWND) {
    // Fast batches share ONE time budget. Waiting for a Windows timer
    // after each short batch would add at least 10 ms per 16 callbacks.
    thread_local! {
        static BURST: Cell<Option<Instant>> = const { Cell::new(None) };
    }
    let start = BURST.take().unwrap_or_else(Instant::now);
    let ran = job_slice(start);
    trace::mark("背景回傳");
    let opening = requests();
    let more = ran.unwrap_or_else(pending_jobs);
    if !opening && !more {
        return;
    }
    // SAFETY: query this thread's queue without removing any input.
    if ran == Some(true) && !opening && start.elapsed() < JOB_TIME && unsafe { GetQueueStatus(QS_INPUT) } >> 16 == 0 && wake() {
        BURST.set(Some(start));
        return;
    }
    // Time expired, input waiting, or App busy: allow input and paint
    // before asking again. The periodic timer also covers a lost wake.
    // SAFETY: this window's own timer, with no callback.
    if unsafe { SetTimer(Some(h), JOB_TIMER, USER_TIMER_MINIMUM, None) } == 0 {
        wake();
    }
}
pub fn invalidate(h: HWND) {
    INTERNAL_PAINT.set(None);
    let _ = unsafe { InvalidateRect(Some(h), None, false) };
}

/// Ask Windows to run the usual paint pass without invalidating undamaged
/// pixels. Any actual update region still takes priority in paint().
fn background_refresh(h: HWND) {
    // SAFETY: the current window on its own thread, no region pointers or
    // synchronous update. Leave child controls to their own invalidations.
    let requested = unsafe {
        IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool()
            && RedrawWindow(Some(h), None, None, RDW_INTERNALPAINT | RDW_NOCHILDREN).as_bool()
    };
    if requested {
        INTERNAL_PAINT.set(Some(h));
    } else {
        invalidate(h);
    }
}
pub fn act(h: HWND, f: impl FnOnce(&mut App)) {
    with(f);
    invalidate(h);
    modals(h);
}

/// Native dialogs pump messages. Keep the guard while asking, without
/// borrowing App, and let only the owner run its own follow-up prompts.
struct DialogGuard;

impl DialogGuard {
    fn enter() -> Option<Self> {
        if BUSY.replace(true) { None } else { Some(Self) }
    }

    fn message(&self, h: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
        let t = wide(text);
        // SAFETY: the strings live until the synchronous call returns.
        unsafe { MessageBoxW(Some(h), PCWSTR(t.as_ptr()), w!("FastEdit"), style) }
    }
}

impl Drop for DialogGuard {
    fn drop(&mut self) {
        BUSY.set(false);
        // Never process another request before the caller applies its answer.
        if DEFERRED.take() {
            wake();
        }
    }
}

pub fn message(h: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let Some(dialog) = DialogGuard::enter() else { return IDCANCEL };
    dialog.message(h, text, style)
}

fn modals(h: HWND) {
    let Some(dialog) = DialogGuard::enter() else {
        DEFERRED.set(true);
        return;
    };
    loop {
        let m = match with(|a| a.next_question(KEY.get().map(|t| t.elapsed()))) {
            Some(Ok(m)) => m,
            Some(Err(Some(wait))) => {
                unsafe { SetTimer(Some(h), ASK_TIMER, wait.as_millis() as u32 + 1, None) };
                break;
            }
            _ => break,
        };
        let tab = m.tab;
        // A question takes the pointer: nothing stays in the air behind it.
        mouse::cancel_drag(h);
        // Brings the tab asked about to the screen, unless the question no longer stands.
        if with(|a| a.present(tab, &m.ask)) != Some(true) {
            with(|a| a.answer(|_| {}));
            continue;
        }
        if unsafe { IsIconic(h) }.as_bool() && !matches!(m.ask, Ask::Error(_)) {
            let _ = unsafe { ShowWindow(h, SW_RESTORE) };
        }
        // Painted now, so that the content can be seen behind the question.
        invalidate(h);
        let _ = unsafe { UpdateWindow(h) };
        let name = with(|a| a.at(tab).map(|i| a.tabs[i].full_name())).flatten();
        let note = with(|a| a.unrecoverable(tab)).flatten();
        match m.ask {
            Ask::Error(t) => {
                dialog.message(h, &t, MB_ICONERROR);
            }
            Ask::SessionError(why) => {
                let prompt = format!("{why}\n\n下次可能無法還原最新的頁籤與設定。仍要結束程式嗎？");
                if dialog.message(h, &prompt, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                    answer(|a| a.allow_failed_exit());
                } else {
                    answer(|a| a.carry_on());
                }
            }
            Ask::Conversion(warning) => {
                let prompt = format!("{}\n\n{}", name.unwrap_or_default(), warning.message());
                let yes = dialog.message(h, &prompt, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES;
                answer(|a| a.confirm_conversion(tab, *warning, yes));
            }
            Ask::Copy => {
                let t = format!("{}\n\n目前是唯讀檢視。要在這台電腦建立副本，並套用等待中的編輯嗎？原檔在存檔前不會變動。\n\n選「否」會放棄等待中的輸入。", name.unwrap_or_default());
                match dialog.message(h, &t, MB_YESNO | MB_ICONQUESTION) {
                    IDYES => answer(|a| a.make_copy(tab)),
                    choice => answer(|a| {
                        if let Some(i) = a.at(tab) {
                            a.tabs[i].buf.copy_asked = false;
                            if choice == IDNO {
                                a.tabs[i].view.queue.clear();
                                a.tabs[i].buf.message = "已放棄等待中的輸入".into();
                            }
                        }
                    }),
                }
            }
            Ask::Unrestorable { why, disabling } => {
                let prompt = format!("{}\n\n{}", name.unwrap_or_default(), unrestorable_question(&why));
                if dialog.message(h, &prompt, MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) == IDOK {
                    answer(|a| a.drop_unrestorable(tab, disabling));
                } else {
                    answer(|_| {});
                }
            }
            Ask::Dirty(after) => {
                let shown = with(|a| a.document_question(tab)).flatten();
                let question = dirty_question(name, note.filter(|_| matches!(after, After::Close)));
                let choice = dialog.message(h, &question, MB_YESNOCANCEL | MB_ICONWARNING);
                answer(|a| a.answer_document(tab, shown, |a| match choice {
                    IDYES => a.save_then(tab, after),
                    IDNO => a.discard_then(tab, after),
                    _ => a.stay(tab),
                }));
            }
            Ask::SaveChanged(approval) => {
                let path = plain(&approval.path.to_string_lossy());
                let action = if approval.missing() { "原檔不在這個位置。要重新建立嗎？" }
                    else { "原檔已變更，或無法確認與原先內容相同。要取代目前的檔案嗎？" };
                let t = format!("{path}\n\n{action}\n選「否」保留修改，之後可以另存新檔。");
                if dialog.message(h, &t, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                    answer(|a| a.replace_named_file(tab, *approval));
                } else {
                    answer(|a| a.stay(tab));
                }
            }
            Ask::Owner(approval) => {
                let path = plain(&approval.path.to_string_lossy());
                let yes = owner_question(&dialog, h, &path);
                answer(|a| if yes { a.accept_owner(tab, *approval) } else { a.stay(tab) });
            }
            Ask::Replace(approval) => {
                let name = plain(&approval.path.to_string_lossy());
                let prompt = format!("{name}\n\n這個檔案已存在。要用目前的內容取代它嗎？");
                let yes = dialog.message(h, &prompt, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES;
                answer(|a| if yes { a.replace_named_file(tab, *approval) } else { a.stay(tab) });
            }
            Ask::Import(batch, text) => {
                let yes = dialog.message(h, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES;
                answer(|a| a.answer_import(batch, yes));
            }
            Ask::Requested(batch, text) => {
                if dialog.message(h, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                    answer(|a| a.requests.push_front(batch));
                    post(|_| {});
                }
            }
            Ask::ManyFiles(paths) => {
                let t = format!("要一次開啟 {} 個檔案嗎？\n\n檔案很多時需要一些時間和記憶體。", paths.len());
                if dialog.message(h, &t, MB_YESNO | MB_ICONQUESTION) == IDYES {
                    answer(|a| a.open_now(paths));
                }
            }
            Ask::SaveAs => {
                let shown = with(|a| a.document_question(tab)).flatten();
                let path = save_name(&dialog, h, &name.unwrap_or_default());
                answer(|a| a.answer_document(tab, shown, |a| match path {
                    Some(p) => a.save(tab, Some(p), false),
                    None => a.stay(tab),
                }));
            }
        }
        // Whatever the answer was, or if nothing was asked after all.
        with(|a| a.answer(|_| {}));
        invalidate(h);
    }
    if with(|a| a.may_quit()) == Some(true) {
        if with(|a| a.gfx.card.ready_to_close()) != Some(true) {
            // A driver may synchronously send messages to this window.
            // Leave the pump and the inbox alive and recheck on wake-up.
            let overdue = with(|a| a.gfx.card.close_overdue(Instant::now())) == Some(true);
            // SAFETY: the timer belongs to this window and has no callback.
            if overdue || unsafe { SetTimer(Some(h), ASK_TIMER, 50, None) } == 0 {
                with(|a| {
                    a.carry_on();
                    a.tab_mut().buf.message = "顯示卡仍在準備，已取消關閉。請稍後再試。".into();
                });
                invalidate(h);
            }
        } else if with(crate::instance::Listener::finish) == Some(true) {
            // No queue lock or App borrow across synchronous destruction.
            // SAFETY: the window belongs to this thread. If it survived
            // an error it still needs a working inbox.
            if let Err(e) = unsafe { DestroyWindow(h) } {
                crate::diagnostics::failure(crate::diagnostics::Stage::Command, Some(e.code().0));
                resume_after_failed_close(h);
            }
        } else {
            wake();
        }
    }
}

fn resume_after_failed_close(h: HWND) {
    // SAFETY: check the original main window on its owning thread.
    if MAIN.load(Ordering::Relaxed) == h.0 as isize && unsafe { IsWindow(Some(h)) }.as_bool() {
        crate::instance::Listener::reopen();
        with(|a| {
            a.carry_on();
            a.tab_mut().buf.message = "無法關閉視窗，請再試一次".into();
        });
        invalidate(h);
    }
}

type TaskDialogFn = unsafe extern "system" fn(*const TASKDIALOGCONFIG, *mut i32, *mut i32, *mut BOOL) -> HRESULT;

#[cfg(test)]
static DIALOG_LOADS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

fn task_dialog() -> Option<TaskDialogFn> {
    // One reference for the lifetime of the cached function, including
    // subsequent dialogs. Cache absence too on systems without v6 controls.
    static FUNCTION: OnceLock<Option<TaskDialogFn>> = OnceLock::new();
    *FUNCTION.get_or_init(|| unsafe {
        #[cfg(test)]
        DIALOG_LOADS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: only the system library or the active common controls assembly.
        let library = LoadLibraryExW(w!("comctl32.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).ok()?;
        let Some(proc) = GetProcAddress(library, s!("TaskDialogIndirect")) else {
            let _ = FreeLibrary(library);
            return None;
        };
        // SAFETY: the documented TaskDialogIndirect signature, with the
        // library retained for the lifetime of the process.
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, TaskDialogFn>(proc))
    })
}

/// Whether to go on although the file becomes the current user's. "Cancel" is
/// the default. The task dialog is looked up at run time, so that a program
/// without the v6 common controls still starts.
fn owner_question(guard: &DialogGuard, h: HWND, path: &str) -> bool {
    const GO: i32 = 100;
    let text = "這個檔案屬於其他使用者。存檔後，擁有者會變成您，其他存取權限不變。要繼續嗎？";
    if let Some(dialog) = task_dialog() {
        let (content, main) = (wide(text), wide(path));
        let buttons = [
            TASKDIALOG_BUTTON { nButtonID: GO, pszButtonText: w!("繼續存檔") },
            TASKDIALOG_BUTTON { nButtonID: IDCANCEL.0, pszButtonText: w!("取消") },
        ];
        let config = TASKDIALOGCONFIG {
            cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
            hwndParent: h,
            dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
            pszWindowTitle: w!("FastEdit"),
            pszMainInstruction: PCWSTR(main.as_ptr()),
            pszContent: PCWSTR(content.as_ptr()),
            cButtons: buttons.len() as u32,
            pButtons: buttons.as_ptr(),
            nDefaultButton: IDCANCEL.0,
            ..Default::default()
        };
        let mut chosen = 0;
        // SAFETY: the strings and buttons live until the dialog closes.
        if unsafe { dialog(&config, &mut chosen, std::ptr::null_mut(), std::ptr::null_mut()) }.is_ok() {
            return chosen == GO;
        }
    }
    let prompt = format!("{path}\n\n{text}\n按「確定」繼續存檔。");
    guard.message(h, &prompt, MB_OKCANCEL | MB_ICONWARNING | MB_DEFBUTTON2) == IDOK
}
fn dirty_question(name: Option<String>, note: Option<&str>) -> String {
    let note = note.map(|n| format!("\n\n{n}")).unwrap_or_default();
    format!("{}\n\n內容還沒有存檔，要先存檔嗎？{note}", name.unwrap_or_default())
}
fn unrestorable_question(why: &str) -> String {
    format!("無法讀取備份的內容。移除這個頁籤後無法再還原。\n原因：{why}\n（共用違規或加密憑證尚未就緒可能只是暫時的。）\n\n按「確定」移除這個頁籤，按「取消」保留。")
}
/// Applies the answer to a question.
fn answer(f: impl FnOnce(&mut App)) {
    with(|a| a.answer(f));
}

/// Room for a few thousand names.
const NAMES: usize = 1 << 18;

fn file_dialog(dialog: &DialogGuard, h: HWND, save: bool, flags: OPEN_FILENAME_FLAGS, title: Option<&str>) -> Option<Vec<u16>> {
    let mut buf = vec![0u16; NAMES];
    let filter: Vec<u16> = "所有檔案\0*.*\0文字檔\0*.txt;*.log;*.sql;*.csv;*.json;*.xml\0\0".encode_utf16().collect();
    let title = title.map(wide);
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: h,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        lpstrTitle: title.as_ref().map_or(PCWSTR::null(), |t| PCWSTR(t.as_ptr())),
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | flags,
        ..Default::default()
    };
    let ok = unsafe { if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) } };
    if !ok.as_bool() {
        if unsafe { CommDlgExtendedError() } == FNERR_BUFFERTOOSMALL {
            dialog.message(h, "一次選的檔案太多，請分批開啟。", MB_ICONWARNING);
        }
        return None;
    }
    Some(buf)
}
fn path_of(units: &[u16]) -> PathBuf {
    let n = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    PathBuf::from(std::ffi::OsString::from_wide(&units[..n]))
}

/// One existing file.
#[cfg(feature = "bench")]
pub fn pick_file(h: HWND) -> Option<PathBuf> {
    let dialog = DialogGuard::enter()?;
    file_dialog(&dialog, h, false, OFN_FILEMUSTEXIST, None).map(|b| path_of(&b))
}
/// Where to save the document called `name`.
fn save_name(dialog: &DialogGuard, h: HWND, name: &str) -> Option<PathBuf> {
    new_name(dialog, h, &format!("另存新檔：{name}"))
}
/// A system dialog pumps messages. A name selected for one document
/// must not apply to a different revision or path by the time it returns.
fn file_question<T>(h: HWND, prompt: impl FnOnce(&DialogGuard, &str, bool) -> Option<T>, run: impl FnOnce(&mut App, T)) {
    let Some(dialog) = DialogGuard::enter() else { return };
    let Some((id, version, name, path, stamp, locked)) = with(|a| {
        let t = a.tab();
        let b = &t.buf;
        let v = crate::tab::Version::Revision(b.token, b.doc.revision());
        (t.id, v, t.full_name(), b.path.clone(), b.stamp, b.locked)
    }) else { return };
    let Some(answer) = prompt(&dialog, &name, locked) else { return };
    drop(dialog);
    act(h, |a| {
        let t = a.tab();
        if t.id == id && t.is(version) && t.buf.path == path && t.buf.stamp == stamp && t.buf.locked == locked {
            run(a, answer);
        } else {
            a.ask(a.id(), Ask::error(crate::diagnostics::Stage::Command, None, "頁籤、內容或檔案位置已改變，沒有執行操作。".into()));
        }
    });
}

fn new_name(dialog: &DialogGuard, h: HWND, title: &str) -> Option<PathBuf> {
    file_dialog(dialog, h, true, OFN_NOTESTFILECREATE | OFN_PATHMUSTEXIST, Some(title)).map(|b| path_of(&b))
}

pub fn destination(h: HWND, rename: bool) {
    let label = if rename { "在原資料夾重新命名" } else { "另存複本" };
    file_question(h, |dialog, name, _| new_name(dialog, h, &format!("{label}（請用新檔名）　{name}")), |a, path| {
        if rename {
            a.change_file(Some(path));
        } else {
            a.save(a.id(), Some(path), true);
        }
    });
}

pub fn attribute(h: HWND) {
    file_question(h, |dialog, name, locked| {
        let action = if locked { "取消" } else { "設定" };
        let text = format!("{name}\n\n要{action}這個檔案的 Windows 唯讀屬性嗎？這會影響其他程式。");
        (dialog.message(h, &text, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES).then_some(())
    }, |a, ()| a.change_file(None));
}

pub fn session_file(h: HWND, save: bool) {
    let Some(dialog) = DialogGuard::enter() else { return };
    let path = if save {
        new_name(&dialog, h, "儲存工作階段（僅檔案清單與檢視位置，請用新檔名）")
    } else {
        file_dialog(&dialog, h, false, OFN_FILEMUSTEXIST, Some("載入 FastEdit 工作階段")).map(|buf| path_of(&buf))
    };
    drop(dialog);
    if let Some(path) = path {
        act(h, |a| if save { a.save_session_file(path) } else { a.load_session_file(path) });
    }
}
/// The files to open; several may be chosen.
pub fn pick_files(h: HWND) -> Vec<PathBuf> {
    let Some(dialog) = DialogGuard::enter() else { return vec![] };
    let Some(buf) = file_dialog(&dialog, h, false, OFN_FILEMUSTEXIST | OFN_ALLOWMULTISELECT, None) else { return vec![] };
    let chosen = fastedit_core::filelist::chosen(&buf).into_iter();
    chosen.map(|(first, name)| name.map_or_else(|| path_of(first), |n| path_of(first).join(path_of(n)))).collect()
}

#[cfg(feature = "bench")]
pub fn pick_folder(h: HWND) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED};
    let _dialog = DialogGuard::enter()?;
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
        let b = BROWSEINFOW {
            hwndOwner: h,
            lpszTitle: w!("選擇要量測的位置"),
            ulFlags: BIF_NEWDIALOGSTYLE | BIF_RETURNONLYFSDIRS,
            ..Default::default()
        };
        let id = SHBrowseForFolderW(&b);
        let mut p = [0u16; 32768];
        let ok = !id.is_null() && SHGetPathFromIDListEx(id, &mut p, GPFIDL_DEFAULT).as_bool();
        CoTaskMemFree(Some(id as _));
        if initialized {
            CoUninitialize();
        }
        ok.then(|| path_of(&p))
    }
}

const UNICODE_TEXT: u32 = windows::Win32::System::Ole::CF_UNICODETEXT.0 as u32;

pub fn set_clipboard(h: HWND, text: &[u16]) -> bool {
    set_clipboard_if(h, text, None) == ClipboardWrite::Done
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ClipboardWrite {
    Done,
    Changed,
    Failed,
}

pub(crate) fn clipboard_sequence() -> u32 {
    // SAFETY: no pointers or handles. Zero cannot authorize a delayed write.
    unsafe { GetClipboardSequenceNumber() }
}

pub(crate) fn write_if_current(expected: Option<u32>, current: impl FnOnce() -> u32, write: impl FnOnce() -> bool) -> ClipboardWrite {
    if expected.is_some_and(|old| old == 0 || old != current()) {
        ClipboardWrite::Changed
    } else if write() {
        ClipboardWrite::Done
    } else {
        ClipboardWrite::Failed
    }
}

fn write_with_retry(
    expected: Option<u32>, open: impl FnMut() -> windows::core::Result<()>, pause: impl FnMut(Duration),
    current: impl FnOnce() -> u32, write: impl FnOnce() -> bool, close: impl FnOnce(),
) -> ClipboardWrite {
    if open_clipboard(open, pause).is_err() {
        return ClipboardWrite::Failed;
    }
    // Check the sequence while we own the clipboard, after any contention.
    // Never retry EmptyClipboard or a transfer of ownership.
    let result = write_if_current(expected, current, write);
    close();
    result
}

pub(crate) fn set_clipboard_if(h: HWND, text: &[u16], expected: Option<u32>) -> ClipboardWrite {
    let mut result = ClipboardWrite::Failed;
    offer_text(text, |m| unsafe {
        // SAFETY: the block is unlocked and belongs to us until SetClipboardData succeeds.
        result = write_with_retry(expected, || OpenClipboard(Some(h)), std::thread::sleep, clipboard_sequence,
            || EmptyClipboard().is_ok() && SetClipboardData(UNICODE_TEXT, Some(HANDLE(m.0))).is_ok(),
            || { let _ = CloseClipboard(); },
        );
        result == ClipboardWrite::Done
    });
    if result == ClipboardWrite::Failed {
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
    }
    result
}

/// The receiver owns the memory only after accepting it.
fn offer_text(text: &[u16], offer: impl FnOnce(HGLOBAL) -> bool) -> bool {
    offer_text_with(text, offer, |m| {
        // SAFETY: only rejected, unlocked blocks are returned to the sender.
        let _ = unsafe { GlobalFree(Some(m)) };
    })
}

fn offer_text_with(text: &[u16], offer: impl FnOnce(HGLOBAL) -> bool, release: impl FnOnce(HGLOBAL)) -> bool {
    let Some(bytes) = std::mem::size_of_val(text).checked_add(size_of::<u16>()) else { return false };
    // SAFETY: GHND is movable, zeroed storage. The allocation includes a terminating
    // NUL and is kept locked for the copy, never through the receiving call.
    unsafe {
        let Ok(m) = GlobalAlloc(GHND, bytes) else { return false };
        let p = GlobalLock(m) as *mut u16;
        if !p.is_null() {
            std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
            let _ = GlobalUnlock(m);
            if offer(m) {
                return true;
            }
        }
        release(m);
        false
    }
}

const PASTE_MAX: usize = 200 * 1024 * 1024;

fn paste_capacity(bytes: usize) -> Option<usize> {
    if bytes > PASTE_MAX {
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
        with(|a| a.tab_mut().buf.message = "剪貼簿內容超過 200 MB，無法貼上".into());
        return None;
    }
    let units = bytes / size_of::<u16>();
    if units == 0 {
        with(|a| a.tab_mut().buf.message = "剪貼簿文字不完整，未貼上".into());
        return None;
    }
    Some(units)
}

/// SAFETY: m is a live CF_UNICODETEXT block, held by the caller throughout the read.
unsafe fn paste_block(m: HGLOBAL) -> Option<Vec<u16>> {
    let capacity = paste_capacity(unsafe { GlobalSize(m) })?;
    let p = unsafe { GlobalLock(m) } as *const u16;
    if p.is_null() {
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
        with(|a| a.tab_mut().buf.message = "無法讀取剪貼簿文字，未貼上".into());
        return None;
    }
    // SAFETY: inspect complete UTF-16 units only, while locked. Do not form
    // a slice over possibly uninitialized padding after the first terminator.
    let Some(len) = (0..capacity).find(|&i| unsafe { *p.add(i) } == 0) else {
        let _ = unsafe { GlobalUnlock(m) };
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
        with(|a| a.tab_mut().buf.message = "剪貼簿文字不完整，未貼上".into());
        return None;
    };
    let mut units = Vec::new();
    let room = units.try_reserve_exact(len).is_ok();
    if room {
        units.extend_from_slice(unsafe { std::slice::from_raw_parts(p, len) });
    }
    let _ = unsafe { GlobalUnlock(m) };
    if !room {
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
        with(|a| a.tab_mut().buf.message = "記憶體不足，無法貼上".into());
        return None;
    }
    Some(units)
}

fn open_clipboard(mut open: impl FnMut() -> windows::core::Result<()>, mut pause: impl FnMut(Duration)) -> windows::core::Result<()> {
    let mut retries = 2;
    while let Err(e) = open() {
        let busy = e.code() == ERROR_ACCESS_DENIED.to_hresult() || e.code() == ERROR_BUSY.to_hresult();
        if retries == 0 || !busy {
            return Err(e);
        }
        retries -= 1;
        pause(Duration::from_millis(1));
    }
    Ok(())
}

fn open_for_paste(h: HWND, open: impl FnMut() -> windows::core::Result<()>, pause: impl FnMut(Duration)) -> bool {
    if let Err(e) = open_clipboard(open, pause) {
        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, Some(e.code().0));
        with(|a| a.tab_mut().buf.message = "無法開啟剪貼簿，請稍後再貼上".into());
        invalidate(h);
        return false;
    }
    true
}

/// The clipboard's UTF-16 units as they are; only copied here, on the screen's thread.
pub fn clipboard(h: HWND) -> Option<Vec<u16>> {
    if !open_for_paste(h, || unsafe { OpenClipboard(Some(h)) }, std::thread::sleep) {
        return None;
    }
    // SAFETY: the clipboard owns this block until closed.
    let text = unsafe {
        let text = match GetClipboardData(UNICODE_TEXT) {
            Ok(d) => paste_block(HGLOBAL(d.0)),
            Err(_) => {
                with(|a| a.tab_mut().buf.message = "剪貼簿中沒有可貼上的文字".into());
                None
            }
        };
        let _ = CloseClipboard();
        text
    };
    if text.is_none() {
        invalidate(h);
    }
    text
}

fn decode_find(expected: i32, read: i32, buf: &[u16]) -> Option<String> {
    if expected != read {
        return None;
    }
    String::from_utf16(buf.get(..usize::try_from(read).ok()?)?).ok()
}

fn find_text() -> Option<String> {
    let edit = FIND.get();
    if edit.is_invalid() {
        return None;
    }
    // SAFETY: the buffer fits a signed character count, including one
    // extra unit to detect growth between the two calls and the terminator.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let len = GetWindowTextLengthW(edit);
        if len < 0 || (len == 0 && GetLastError() != ERROR_SUCCESS) {
            return None;
        }
        let size = len.checked_add(2)? as usize;
        let mut buf = Vec::new();
        buf.try_reserve_exact(size).ok()?;
        buf.resize(size, 0);
        SetLastError(ERROR_SUCCESS);
        let n = GetWindowTextW(edit, &mut buf);
        if n == 0 && GetLastError() != ERROR_SUCCESS {
            return None;
        }
        decode_find(len, n, &buf)
    }
}

fn find_problem(h: HWND) {
    with(|a| {
        let tab = a.tab_mut();
        tab.view.invalidate_find();
        tab.buf.message = "無法讀取完整文字，請重新輸入".into();
    });
    invalidate(h);
}

pub fn show_find(h: HWND, goto: Option<bool>) {
    let Some(previous) = with(|a| a.find_open) else { return };
    if previous == Some(false) && goto == previous {
        let edit = FIND.get();
        // SAFETY: refocus our native control without replacing the query.
        unsafe {
            let _ = SetFocus(Some(edit));
            SendMessageW(edit, windows::Win32::UI::Controls::EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        return;
    }
    if previous == Some(false) {
        let text = find_text();
        if text.is_none() {
            find_problem(h);
        }
        LAST_FIND.set(text.unwrap_or_default());
    }
    display_find(h, goto, "");
}

fn display_find(h: HWND, goto: Option<bool>, text: &str) -> bool {
    // SAFETY: the window owns the edit and the string lives through WM_SETTEXT.
    unsafe {
        let e = FIND.get();
        if goto.is_some() && SetWindowTextW(e, PCWSTR(wide(text).as_ptr())).is_err() {
            find_problem(h);
            return false;
        }
        if with(|a| a.find_open = goto).is_none() {
            return false;
        }
        if goto.is_some() {
            place_find(h);
            let _ = ShowWindow(e, SW_SHOW);
            let _ = SetFocus(Some(e));
        } else {
            let _ = ShowWindow(e, SW_HIDE);
            let _ = SetFocus(Some(h));
        }
    }
    invalidate(h);
    true
}

struct FindFont(HFONT);
impl Drop for FindFont {
    fn drop(&mut self) {
        // SAFETY: only fonts created here are owned, never the stock fallback.
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

fn update_find_font(dpi: u32) {
    // SAFETY: the face name is a constant, terminated string.
    let font = unsafe {
        CreateFontW(-(14 * dpi.clamp(48, 960) as i32 / 96), 0, 0, 0, 400, 0, 0, 0,
            DEFAULT_CHARSET, OUT_DEFAULT_PRECIS, CLIP_DEFAULT_PRECIS, CLEARTYPE_QUALITY, 0, w!("Microsoft JhengHei UI"))
    };
    set_find_font(font);
}

fn set_find_font(font: HFONT) {
    let next = (!font.is_invalid()).then(|| FindFont(font));
    let edit = FIND.get();
    if edit.is_invalid() || (next.is_none() && FIND_FONT.with_borrow(Option::is_some)) {
        return;
    }
    // SAFETY: the old font remains valid until the EDIT has switched.
    unsafe {
        let handle = next.as_ref().map_or_else(|| GetStockObject(DEFAULT_GUI_FONT).0, |font| font.0.0);
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(handle as usize)), Some(LPARAM(1)));
    }
    FIND_FONT.set(next);
}

fn release_find_font() {
    if let Some(_owned) = FIND_FONT.take() {
        let edit = FIND.get();
        if !edit.is_invalid() {
            // SAFETY: detach before dropping the last owned font.
            unsafe { SendMessageW(edit, WM_SETFONT, Some(WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize)), None) };
        }
    }
}

/// The find box lies below the tabs, however many rows they take.
fn place_find(h: HWND) {
    let (below, dpi) = with(|a| (a.strip.height() as i32, a.dpi as i32))
        .unwrap_or_else(|| (0, unsafe { GetDpiForWindow(h) } as i32));
    let s = |v: i32| v * dpi / 96;
    FIND_BELOW.set(below);
    let _ = unsafe { MoveWindow(FIND.get(), s(8), s(below + 7), s(310), s(24), true) };
}
pub fn find(h: HWND, back: bool) {
    let Some(mode) = with(|a| a.find_open) else { return };
    if mode != Some(false) {
        let query = LAST_FIND.take();
        if !display_find(h, Some(false), &query) {
            LAST_FIND.set(query);
            return;
        }
        if query.is_empty() {
            return;
        }
    }
    match find_text() {
        Some(t) => act(h, |a| a.find(t, back)),
        None => find_problem(h),
    }
}

// Accept half/full-width decimal numbers, with optional thousands
// separators. Stripping every comma would turn a typo into another line.
fn line_number(text: &str) -> Option<u64> {
    let mut value = 0u64;
    let mut digits = 0usize;
    let mut grouped = false;
    for c in text.trim().chars() {
        let digit = match c {
            '0'..='9' => c as u64 - '0' as u64,
            '０'..='９' => c as u64 - '０' as u64,
            ',' | '，' if digits == 3 || (!grouped && (1..=2).contains(&digits)) => {
                grouped = true;
                digits = 0;
                continue;
            }
            _ => return None,
        };
        value = value.checked_mul(10)?.checked_add(digit)?;
        digits += 1;
    }
    (value > 0 && (!grouped || digits == 3)).then_some(value)
}

fn find_key(h: HWND, vk: VIRTUAL_KEY, system: bool, shift: bool, ctrl: bool) -> bool {
    match vk {
        VK_F if ctrl && !system && unsafe { GetKeyState(VK_MENU.0 as i32) } >= 0 => show_find(h, Some(false)),
        VK_RETURN if with(|a| a.find_open) == Some(Some(true)) => {
            let Some(t) = find_text() else {
                find_problem(h);
                return true;
            };
            if let Some(n) = line_number(&t) {
                act(h, |a| a.push(Cmd::GotoLine(n)));
                show_find(h, None);
            } else {
                act(h, |a| a.tab_mut().buf.message = "行號無效或過大，請輸入正整數，例如 1 或 1,234".into());
            }
        }
        VK_RETURN | VK_F3 => find(h, shift),
        VK_ESCAPE => show_find(h, None),
        VK_C if system && !ctrl && with(|a| a.find_open) == Some(Some(false)) => {
            act(h, |a| a.match_case = !a.match_case);
            find(h, false);
        }
        _ => return false,
    }
    true
}

pub fn zoom(h: HWND, d: f32) {
    act(h, |a| a.zoom(d));
}

enum KeyAction {
    Editing(Cmd),
    Command(&'static commands::Command),
}

fn shortcut(vk: VIRTUAL_KEY, mods: Mods, right_alt: bool) -> Option<KeyAction> {
    // AltGr arrives as Ctrl+Right Alt. Its character belongs to WM_CHAR.
    if mods.ctrl && right_alt {
        return None;
    }
    if !mods.alt {
        if let Some(c) = editing_key(vk, mods.ctrl, mods.shift) {
            return Some(KeyAction::Editing(c));
        }
    }
    commands::for_keys(Chord { mods, key: vk.0 }).map(KeyAction::Command)
}

fn key_action(vk: VIRTUAL_KEY) -> Option<KeyAction> {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let mods = Mods { ctrl: down(VK_CONTROL), shift: down(VK_SHIFT), alt: down(VK_MENU) };
    shortcut(vk, mods, down(VK_RMENU))
}

// TranslateMessage can enqueue a character even for Ctrl+Alt. A modal
// opened by the command could consume it before DispatchMessage returns.
fn route_message(h: HWND, m: &MSG, translate: impl FnOnce(&MSG), dispatch: impl FnOnce(&MSG)) {
    let command = m.hwnd == h && matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN)
        && matches!(key_action(VIRTUAL_KEY(m.wParam.0 as u16)), Some(KeyAction::Command(_)));
    if !command {
        translate(m);
    }
    dispatch(m);
}

fn key(h: HWND, vk: VIRTUAL_KEY, system: bool) -> bool {
    match key_action(vk) {
        Some(KeyAction::Editing(c)) => {
            if with(|a| a.tab().view.comp.is_some()) == Some(true) {
                return false;
            }
            act(h, |a| a.push(c));
        }
        Some(KeyAction::Command(c)) => {
            if system {
                // A command may open its own message loop before returning.
                ALT_COMMAND.set(true);
            }
            commands::invoke(h, c);
        }
        None => return false,
    }
    true
}

// ---- Input method ----------------------------------------------------------------------

fn ime_string(c: HIMC, what: IME_COMPOSITION_STRING) -> Option<Vec<u16>> {
    // SAFETY: the input context is held by composition. Both sizes are
    // in bytes. A changed or failed second read must not insert padding.
    unsafe {
        let n = ImmGetCompositionStringW(c, what, None, 0);
        if n < 0 || n % 2 != 0 {
            return None;
        }
        let mut v = Vec::new();
        if n != 0 {
            let len = n as usize / 2;
            v.try_reserve_exact(len).ok()?;
            v.resize(len, 0);
            if ImmGetCompositionStringW(c, what, Some(v.as_mut_ptr() as _), n as u32) != n {
                return None;
            }
        }
        Some(v)
    }
}
/// Puts the candidate window at the caret, below the line.
fn ime_place(h: HWND, (x, y, lh): (i32, i32, i32)) {
    unsafe {
        // Some input methods ask the system caret instead.
        let _ = SetCaretPos(x, y);
        let c = ImmGetContext(h);
        if c.is_invalid() {
            return;
        }
        let p = POINT { x, y };
        let _ = ImmSetCompositionWindow(c, &COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: p, rcArea: RECT::default() });
        let area = RECT { left: x, top: y, right: x + 2, bottom: y + lh };
        let f = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x, y: y + lh }, rcArea: area };
        let _ = ImmSetCandidateWindow(c, &f);
        let _ = ImmReleaseContext(h, c);
    }
}
/// A synchronous completion can call back with several messages. END
/// alone (or after a failed read) is not proof that text was inserted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Completion {
    Idle,
    Waiting,
    WaitingEmpty,
    EndedEmpty,
    Inserted,
    Queued,
    Cancelling,
    Failed,
}

thread_local! {
    static COMPLETION: Cell<Completion> = const { Cell::new(Completion::Idle) };
    // A failed read may leave the same empty placeholder as a fresh START.
    // Even a late END cannot establish what was in that composition.
    static UNRESOLVED: Cell<Option<(u64, u64)>> = const { Cell::new(None) };
    // Reject stale consent even if a new input looks identical or a read fails.
    static INPUT_CHANGE: Cell<u64> = const { Cell::new(0) };
}

fn ime_target(a: &App) -> (u64, u64) {
    (a.id(), a.tab().buf.token)
}

fn unresolved(a: &App) -> bool {
    UNRESOLVED.get() == Some(ime_target(a))
}

fn start_composition(a: &mut App) {
    INPUT_CHANGE.set(INPUT_CHANGE.get().wrapping_add(1));
    if COMPLETION.get() != Completion::Idle {
        // This is a different composition from the one we asked to finish.
        COMPLETION.set(Completion::Failed);
    } else if a.tab().view.comp.is_none() {
        UNRESOLVED.set(None);
    }
    a.tab_mut().view.comp.get_or_insert_with(Default::default);
}

fn end_composition(a: &mut App) {
    let Some((text, _)) = &a.tab().view.comp else { return };
    match COMPLETION.get() {
        Completion::Idle if !unresolved(a) => {} // ordinary IME cancellation
        Completion::Cancelling => return, // the caller rechecks the target after notification
        Completion::WaitingEmpty if text.is_empty() && !unresolved(a) => {
            COMPLETION.set(Completion::EndedEmpty);
        }
        _ => {
            // An END during forced completion is not a discard decision.
            if COMPLETION.get() != Completion::Idle {
                COMPLETION.set(Completion::Failed);
            }
            UNRESOLVED.set(Some(ime_target(a)));
            return;
        }
    }
    a.tab_mut().view.comp = None;
}

fn composition(h: HWND, flags: u32) {
    // Capture both strings before any modal can change focus. An IME can
    // commit one word and begin the next in the very same message.
    let (result, next) = unsafe {
        let c = ImmGetContext(h);
        let result = if !c.is_invalid() && flags & GCS_RESULTSTR.0 != 0 {
            ime_string(c, GCS_RESULTSTR).and_then(|s| String::from_utf16(&s).ok())
        } else {
            None
        };
        let next = if !c.is_invalid() && flags & GCS_COMPSTR.0 != 0 {
            ime_string(c, GCS_COMPSTR).map(|t| {
                let cur = ImmGetCompositionStringW(c, GCS_CURSORPOS, None, 0).max(0) as usize & 0xFFFF;
                let cur = cur.min(t.len());
                (t, cur)
            })
        } else {
            None
        };
        if !c.is_invalid() {
            let _ = ImmReleaseContext(h, c);
        }
        (result, next)
    };
    act(h, |a| apply_composition(a, flags, result, next));
}

fn apply_composition(a: &mut App, flags: u32, result: Option<String>, next: Option<(Vec<u16>, usize)>) {
    let missing_result = flags & GCS_RESULTSTR.0 != 0 && result.is_none();
    let missing_next = flags & GCS_COMPSTR.0 != 0 && next.is_none();
    let target = ime_target(a);
    let protected = COMPLETION.get() != Completion::Idle || unresolved(a);
    if flags & (GCS_COMPSTR.0 | GCS_RESULTSTR.0) != 0 {
        INPUT_CHANGE.set(INPUT_CHANGE.get().wrapping_add(1));
    }
    let previous = if result.is_some() { a.tab_mut().view.comp.take() } else { None };
    // A single notification may commit several results, with no START
    // or composition text for the second one. Keep it if insertion fails.
    let fallback = if previous.as_ref().is_none_or(|(text, _)| text.is_empty()) {
        result.as_ref().map(|s| {
            let units: Vec<u16> = s.encode_utf16().collect();
            let cursor = units.len();
            (units, cursor)
        })
    } else {
        None
    };
    let nonempty = result.as_ref().is_some_and(|s| !s.is_empty());
    let inserted = result.map(|text| {
        if text.is_empty() {
            return Insertion::Rejected;
        }
        a.push_with_result(Cmd::Insert(text, EditKind::Single))
    });
    let failed = inserted == Some(Insertion::Rejected) && (protected || nonempty);
    // Another COMPSTR (here or in a later message) belongs to the
    // next word. Keep a separate warning until it is safe to show it.
    if failed && nonempty && ime_target(a) == target {
        const MISSED: &str = "輸入法送出的文字未插入，請確認內容後重新輸入";
        let id = a.id();
        if !a.modals.iter().any(|m| m.tab == id && matches!(&m.ask, Ask::Error(s) if s == MISSED)) {
            a.ask(id, Ask::Error(MISSED.into()));
        }
        a.tab_mut().buf.message.push_str("。輸入法文字未插入");
    }
    // Only an actual failure retains preedit. An earlier unresolved
    // result in the same notification still needs the user's decision.
    let earlier_failure = COMPLETION.get() == Completion::Failed && unresolved(a) && previous.is_some();
    if ime_target(a) == target && (failed || earlier_failure) {
        // The fallback belongs to this result. Never restore a later,
        // accepted result in place of an earlier failed one.
        a.tab_mut().view.comp = if earlier_failure { previous } else { fallback.or(previous) };
        UNRESOLVED.set(Some(target));
    } else if matches!(inserted, Some(Insertion::Applied | Insertion::Queued)) {
        UNRESOLVED.set(None);
    }
    if let Some((text, cur)) = next {
        if !text.is_empty() {
            a.tab_mut().view.comp = Some((text, cur));
        } else if !protected && !missing_result && !failed {
            a.tab_mut().view.comp = None;
        }
    } else if flags == 0 && !protected {
        a.tab_mut().view.comp = None;
    }
    if missing_next || missing_result {
        a.tab_mut().view.comp.get_or_insert_with(Default::default);
        UNRESOLVED.set(Some(ime_target(a)));
        // A queued question cannot appear while the IME still has focus.
        a.tab_mut().buf.message = "未能完整讀取組字，請確認輸入後再試".into();
    }
    if missing_result {
        a.carry_on();
        a.call_off();
        a.ask(a.id(), Ask::error(crate::diagnostics::Stage::Input, None, "無法完整讀取輸入法送出的文字，請重新輸入".into()));
    }
    if unresolved(a) && a.tab().view.comp.is_some() {
        explain_cancel(a);
    }
    if !matches!(COMPLETION.get(), Completion::Idle | Completion::Failed | Completion::Cancelling) {
        if missing_result || missing_next || failed || flags == 0 {
            // A subsequent success or END must not mask a lost result.
            COMPLETION.set(Completion::Failed);
        } else if inserted == Some(Insertion::Queued) {
            COMPLETION.set(Completion::Queued);
        } else if COMPLETION.get() != Completion::Queued {
            if a.tab().view.comp.is_some() {
                if COMPLETION.get() != Completion::WaitingEmpty || a.tab().view.comp.as_ref().is_some_and(|(t, _)| !t.is_empty()) {
                    COMPLETION.set(Completion::Waiting);
                }
            } else if inserted == Some(Insertion::Applied) {
                COMPLETION.set(Completion::Inserted);
            }
        }
    }
}

/// A request to complete composition can fail or return before its
/// result is delivered. Never move the insertion point in either case.
#[must_use]
pub fn finish_composition(h: HWND) -> bool {
    request_completion(h, || { let _ = notify_ime(h, CPS_COMPLETE); })
}

fn notify_ime(h: HWND, action: NOTIFY_IME_INDEX) -> bool {
    #[cfg(test)]
    if let Some(ime) = if action == CPS_CANCEL { TEST_CANCEL.get() } else { TEST_IME.get() } {
        ime(h);
        return action != CPS_CANCEL || !TEST_CANCEL_FAILED.get();
    }
    // SAFETY: release the window's input context after the synchronous
    // call, with no borrow of App across the IME callback.
    unsafe {
        let c = ImmGetContext(h);
        if c.is_invalid() {
            return false;
        }
        let accepted = ImmNotifyIME(c, NI_COMPOSITIONSTR, action, 0).as_bool();
        let _ = ImmReleaseContext(h, c);
        accepted
    }
}

// Stand in for the input method's synchronous answers.
#[cfg(test)]
thread_local! {
    static TEST_IME: Cell<Option<fn(HWND)>> = const { Cell::new(None) };
    static TEST_CANCEL: Cell<Option<fn(HWND)>> = const { Cell::new(None) };
    static TEST_CANCEL_FAILED: Cell<bool> = const { Cell::new(false) };
}
const NOT_SENT: &str = "輸入法沒有送出文字，操作未執行。請重試或按 Esc 取消組字";

fn explain_cancel(a: &mut App) {
    let message = &mut a.tab_mut().buf.message;
    if message.is_empty() {
        *message = NOT_SENT.into();
    } else if !message.contains("Esc 取消組字") {
        message.push_str("。可按 Esc 取消組字");
    }
}

// Only explicit Escape can abandon a failed composition during editing.
// A native cancellation may report new input before it returns.
fn cancel_unresolved(h: HWND) -> bool {
    if COMPLETION.get() != Completion::Idle {
        return false;
    }
    let Some(Some(target)) = with(|a| (unresolved(a) && a.tab().view.comp.is_some()).then(|| ime_target(a))) else {
        return false;
    };
    let _dialog = DialogGuard::enter();
    let before = INPUT_CHANGE.get();
    COMPLETION.set(Completion::Cancelling);
    // Esc explicitly dismisses even a stale preedit with no context.
    let _ = notify_ime(h, CPS_CANCEL);
    COMPLETION.set(Completion::Idle);
    with(|a| {
        if before == INPUT_CHANGE.get() && ime_target(a) == target && unresolved(a) {
            a.tab_mut().view.comp = None;
            UNRESOLVED.set(None);
            INPUT_CHANGE.set(before.wrapping_add(1));
            a.tab_mut().buf.message = "已取消尚未送出的組字".into();
        }
    });
    invalidate(h);
    true
}

fn request_completion(h: HWND, notify: impl FnOnce()) -> bool {
    if COMPLETION.get() != Completion::Idle {
        return false;
    }
    let seen = |a: &App| (a.tab().buf.doc.revision(), a.tab().buf.message.clone(), a.modals.len());
    let Some(pending) = with(|a| {
        let (text, _) = a.tab().view.comp.as_ref()?;
        let empty = text.is_empty() && !unresolved(a);
        Some((ime_target(a), seen(a), empty))
    }) else { return false };
    let Some((target, before, empty)) = pending else { return true };
    // A dialog must not take focus from inside the IME callback. An
    // invalidation schedules any queued questions after the call.
    let guard = DialogGuard::enter();
    COMPLETION.set(if empty { Completion::WaitingEmpty } else { Completion::Waiting });
    notify();
    let outcome = COMPLETION.replace(Completion::Idle);
    drop(guard);
    let done = with(|a| {
        if ime_target(a) != target {
            return false;
        }
        if a.tab().view.comp.is_some() {
            UNRESOLVED.set(Some(target));
            if seen(a) == before {
                a.tab_mut().buf.message = if outcome == Completion::Failed {
                    NOT_SENT
                } else {
                    "輸入法仍在組字，請完成選字或按 Esc 取消組字"
                }.into();
            }
            explain_cancel(a);
            return false;
        }
        if outcome == Completion::Queued {
            if a.tab().buf.message.is_empty() || seen(a) == before {
                a.tab_mut().buf.message = "輸入的文字正在等候套用，請稍後再操作".into();
            }
            return false;
        }
        let done = outcome == Completion::Inserted || (outcome == Completion::EndedEmpty && seen(a) == before);
        // Say why nothing happened, unless something else already does.
        if !done && seen(a) == before {
            a.tab_mut().buf.message = NOT_SENT.into();
        }
        done && !a.tab().view.pending_edits()
    }) == Some(true);
    if !done {
        invalidate(h);
    }
    done
}

#[cfg(test)]
type DiscardPrompt = fn(HWND) -> bool;
#[cfg(test)]
thread_local!(static TEST_DISCARD: Cell<Option<DiscardPrompt>> = const { Cell::new(None) });

fn confirm_discard(h: HWND, _dialog: &DialogGuard) -> bool {
    #[cfg(test)]
    { TEST_DISCARD.get().is_some_and(|ask| ask(h)) }
    #[cfg(not(test))]
    {
        _dialog.message(h, "輸入法未能完成組字。要放棄尚未送出的組字並繼續關閉嗎？", MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES
    }
}

// Closing is the one action that may offer a way out when the input
// method stops responding. No borrow spans either nested message loop.
fn finish_before_close(h: HWND) -> bool {
    if dialog_open() || COMPLETION.get() != Completion::Idle {
        return false;
    }
    let snapshot = |a: &App| {
        let t = a.tab();
        let comp = t.view.comp.as_ref()?;
        if !t.view.queue.is_empty() || HIGH.get().is_some() {
            return None;
        }
        Some((ime_target(a), t.buf.doc.revision(), t.view.anchor, t.view.caret, comp.clone()))
    };
    let before = with(|a| snapshot(a)).flatten();
    if finish_composition(h) {
        return true;
    }
    let Some(before) = before else { return false };
    if with(|a| snapshot(a).as_ref() == Some(&before)) != Some(true) {
        return false;
    }
    let Some(dialog) = DialogGuard::enter() else { return false };
    let change = INPUT_CHANGE.get();
    let unchanged = |a: &App| change == INPUT_CHANGE.get() && snapshot(a).as_ref() == Some(&before);
    if !confirm_discard(h, &dialog) || with(|a| unchanged(a)) != Some(true) {
        return false;
    }
    // The input method may commit or start a different word while
    // cancelling. Never let consent for the old word discard that input.
    COMPLETION.set(Completion::Cancelling);
    let accepted = notify_ime(h, CPS_CANCEL);
    let outcome = COMPLETION.replace(Completion::Idle);
    let discarded = with(|a| {
        if outcome != Completion::Cancelling || !unchanged(a) {
            return false;
        }
        if !accepted {
            a.tab_mut().buf.message = "輸入法無法取消組字，未關閉。請確認輸入或按 Esc 取消組字".into();
            return false;
        }
        a.tab_mut().view.comp = None;
        UNRESOLVED.set(None);
        INPUT_CHANGE.set(change.wrapping_add(1));
        true
    }) == Some(true);
    if !discarded {
        invalidate(h);
    }
    discarded
}

// ---- Messages --------------------------------------------------------------------------

fn begin_paint(h: HWND, ps: &mut PAINTSTRUCT) -> bool {
    // WM_PAINT may combine our internal request with a real invalidation.
    // SAFETY: same thread and window, ps is writable through BeginPaint
    // and remains live until the matching EndPaint below.
    let internal = INTERNAL_PAINT.take() == Some(h) && !unsafe { GetUpdateRect(h, None, false) }.as_bool();
    let dc = unsafe { BeginPaint(h, ps) };
    internal && !dc.is_invalid() && ps.rcPaint == RECT::default() && !ps.fErase.as_bool()
}

fn paint(h: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let internal = begin_paint(h, &mut ps);
    let r = with(|a| {
        let caret = a.paint_window(internal);
        (caret, flagged(a.tab().title(), a.draw_failures), a.tab().view.scroll, a.draw_failures)
    });
    if with(|a| a.find_open.is_some() && a.strip.height() as i32 != FIND_BELOW.get()) == Some(true) {
        place_find(h);
    }
    let _ = unsafe { EndPaint(h, &ps) };
    let Some((caret, title, (pos, page, range), failures)) = r else { return };
    if failures > 0 {
        // EndPaint has taken the window as drawn: ask again, ever less often.
        // SAFETY: our own window; the same timer is only set anew.
        unsafe { SetTimer(Some(h), REDRAW_TIMER, redraw_delay(failures), None) };
    }
    thread_local! {
        static TITLE: RefCell<String> = const { RefCell::new(String::new()) };
        static BAR: Cell<(i32, u32)> = const { Cell::new((-1, 0)) };
    }
    if TITLE.with(|t| *t.borrow() != title) {
        let t = wide(&title);
        let _ = unsafe { SetWindowTextW(h, PCWSTR(t.as_ptr())) };
        TITLE.with(|t| *t.borrow_mut() = title);
    }
    let scale = |v: u64| (v as u128 * SCROLL as u128 / range as u128) as i32;
    let bar = (scale(pos), scale(page).max(1) as u32);
    if BAR.replace(bar) != bar {
        let s = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL | SIF_DISABLENOSCROLL,
            nMin: 0,
            nMax: SCROLL,
            nPage: bar.1,
            nPos: bar.0,
            nTrackPos: 0,
        };
        unsafe { windows::Win32::UI::Controls::SetScrollInfo(h, SB_VERT, &s, true) };
    }
    // SetCaretPos acts on the focused control, including the native EDIT.
    if let Some(c) = caret.filter(|_| unsafe { GetFocus() } == h) {
        ime_place(h, c);
    }
    card(h);
    modals(h);
}
const SCROLL: i32 = 1_000_000;

/// Milliseconds before a frame that failed is tried again.
pub(crate) fn redraw_delay(failures: u32) -> u32 {
    (50 << failures.saturating_sub(1).min(7)).min(5000)
}
/// The window's title, saying so once drawing keeps failing.
pub(crate) fn flagged(title: String, failures: u32) -> String {
    if failures < 5 { title } else { format!("（畫面無法更新）{title}") }
}

#[cfg(all(test, not(feature = "bench")))]
mod requests_test;

#[cfg(test)]
mod operation_tests;

pub(crate) fn dialog_open() -> bool {
    BUSY.get()
}

fn requests() -> bool {
    if BUSY.get() {
        DEFERRED.set(true);
        return false;
    }
    // Restoring sends WM_SIZE and WM_SETFOCUS synchronously. Release
    // the App borrow first so these messages can update the editor.
    let front = with(|a| {
        if !std::mem::take(&mut a.front_requested) {
            return None;
        }
        // A request delivered while a quit was waiting for a dialog or
        // a save must not restore the window only to have it close.
        a.carry_on();
        Some(a.hwnd)
    }).flatten();
    if let Some(h) = front {
        // SAFETY: this is the live window on its own UI thread.
        unsafe {
            if IsIconic(h).as_bool() {
                let _ = ShowWindow(h, SW_RESTORE);
            }
            let _ = SetForegroundWindow(h);
        }
    }
    with(|a| a.open_requests(KEY.get().map(|t| t.elapsed()))) == Some(true)
}

/// The initial length excludes the terminator. A failed, partial, or
/// unterminated second read must not reuse the previous path in the buffer.
fn dropped_paths(count: u32, mut query: impl FnMut(u32, Option<&mut [u16]>) -> u32) -> Vec<PathBuf> {
    let mut buf = vec![0u16; 32768];
    (0..count).filter_map(|i| {
        let n = query(i, None) as usize;
        if n == 0 || n >= buf.len() {
            return None;
        }
        buf[n] = u16::MAX;
        if query(i, Some(&mut buf[..=n])) as usize != n || buf[n] != 0 || buf[..n].contains(&0) {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])))
    }).collect()
}

fn accept_drop(h: HWND, count: u32, files: Vec<PathBuf>) {
    let unread = count.saturating_sub(files.len() as u32);
    let open = !files.is_empty() && finish_composition(h);
    if !open && unread == 0 && count != 0 {
        return;
    }
    act(h, |a| {
        if unread != 0 || count == 0 {
            let why = if count == 0 {
                "無法讀取拖放的檔案清單，沒有開啟檔案".into()
            } else {
                format!("有 {unread} 個拖放檔案無法讀取名稱，未開啟這些檔案")
            };
            a.ask(a.id(), Ask::error(crate::diagnostics::Stage::Open, None, why));
        }
        if open {
            a.open_files(files);
        }
    });
}

// A driver or SetWindowPos may reenter while App is borrowed. Consume
// each value only after acquiring App, before resizing can reenter again.
fn apply_geometry(h: HWND, received: bool) {
    if PENDING_SIZE.get().is_none() && PENDING_DPI.get().is_none() {
        return;
    }
    let reposition = with(|a| {
        let dpi = PENDING_DPI.take();
        if let Some(dpi) = dpi {
            a.dpi = dpi as f32;
        }
        if let Some((x, y)) = PENDING_SIZE.take() {
            a.size = (x, y);
            a.gfx.resize(x, y);
        }
        a.lay_strip();
        dpi.is_some() || (a.find_open.is_some() && a.strip.height() as i32 != FIND_BELOW.get())
    });
    if reposition == Some(true) && !FIND.get().is_invalid() {
        place_find(h);
    }
    // Wake once on receipt, even inside paint. If a nested loop is
    // still busy do not keep invalidating until the resize can run.
    if received || reposition.is_some() {
        invalidate(h);
    }
}

pub(crate) fn sign_out_request() -> std::sync::Weak<()> {
    SIGN_OUT.with_borrow(std::sync::Arc::downgrade)
}

fn handle(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
    mouse::finish_loss(h);
    if !matches!(m, WM_SIZE | WM_DPICHANGED | WM_DESTROY) {
        apply_geometry(h, false);
    }
    if is_composition(m) || matches!(m, WM_SETFOCUS | WM_KILLFOCUS | WM_SYSCHAR | WM_DESTROY) {
        HIGH.set(None);
    }
    let shift = || unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    match m {
        WM_APP | WM_TIMER if m == WM_APP || w.0 == JOB_TIMER => {
            if m == WM_TIMER {
                // SAFETY: only cancel our own continuation timer.
                let _ = unsafe { KillTimer(Some(h), JOB_TIMER) };
                #[cfg(feature = "bench")]
                with(|a| a.stats.job_timers += 1);
            }
            jobs(h);
            // What these were waiting for has only just been read.
            with(|a| a.in_background(|a| a.pump()));
            background_refresh(h);
            modals(h);
        }
        WM_PAINT => paint(h),
        WM_ERASEBKGND => return Some(1),
        // Lets a measurement make the window larger than the build machine's screen.
        #[cfg(feature = "bench")]
        WM_GETMINMAXINFO => {
            if l.0 == 0 {
                return Some(0);
            }
            // SAFETY: WM_GETMINMAXINFO supplies a writable structure for this call.
            let info = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
            info.ptMaxTrackSize = POINT { x: 8192, y: 8192 };
        }
        WM_SIZE => {
            let (x, y) = ((l.0 & 0xFFFF) as u32, (l.0 >> 16 & 0xFFFF) as u32);
            PENDING_SIZE.set(Some((x, y)));
            apply_geometry(h, true);
        }
        WM_DPICHANGED => {
            if l.0 == 0 {
                return Some(0);
            }
            // SAFETY: copy the suggested rectangle before SetWindowPos can reenter.
            let r = unsafe { *(l.0 as *const RECT) };
            let dpi = (w.0 & 0xFFFF).clamp(48, 960) as u32;
            PENDING_DPI.set(Some(dpi));
            update_find_font(dpi);
            let f = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = unsafe { SetWindowPos(h, None, r.left, r.top, r.right.saturating_sub(r.left), r.bottom.saturating_sub(r.top), f) };
            apply_geometry(h, true);
        }
        WM_TIMER if w.0 == CARD_TIMER => card(h),
        WM_TIMER if w.0 == REDRAW_TIMER => {
            // SAFETY: only cancel our own retry timer.
            let _ = unsafe { KillTimer(Some(h), REDRAW_TIMER) };
            invalidate(h);
        }
        WM_TIMER if w.0 == TIP_TIMER => mouse::tip_due(h),
        WM_TIMER if w.0 == mouse::DRAG_TIMER => mouse::drag_due(h),
        WM_TIMER if w.0 == ASK_TIMER => {
            let _ = unsafe { KillTimer(Some(h), ASK_TIMER) };
            modals(h);
        }
        WM_TIMER => {
            background::kick();
            jobs(h);
            with(|a| {
                #[cfg(feature = "bench")]
                crate::boot::check_open(a);
                a.blink = !a.blink || !a.focused;
                a.in_background(|a| {
                    a.pump();
                    a.recount_lines(Instant::now());
                    a.checkpoint(false);
                })
            });
            invalidate(h);
            // A minimised window is not painted, so a question or the end of the program
            // that these brought would otherwise wait. A dialog open now is not entered
            // twice: `modals` sees to that.
            modals(h);
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let on = m == WM_SETFOCUS;
            unsafe {
                if on {
                    // Never shown; it tells input methods where typing happens.
                    let _ = CreateCaret(h, None, 1, 20);
                } else {
                    let _ = DestroyCaret();
                }
            }
            if !on {
                ALT_COMMAND.set(false);
                mouse::abandon(h);
            }
            with(|a| {
                a.focused = on;
                if !on {
                    // Ctrl may be let go in another window, unseen.
                    a.recent.release();
                }
            });
            invalidate(h);
        }
        WM_COMMAND if l.0 == 0 => {
            if let Some(c) = commands::by_id(w.0 & 0xFFFF) {
                commands::invoke_on(h, c, MENU_ON.take());
            }
        }
        // The menu bar, not a menu of our own. A background result may change the tab on
        // screen while it is open.
        WM_ENTERMENULOOP if w.0 == 0 => {
            MENU_ON.set(with(|a| a.id()));
            return None;
        }
        WM_COMMAND => return None,
        WM_INITMENUPOPUP => {
            commands::about_to_show(HMENU(w.0 as _));
            return None;
        }
        WM_KEYUP | WM_SYSKEYUP if VIRTUAL_KEY(w.0 as u16) == VK_CONTROL => {
            with(|a| a.recent.release());
            return None;
        }
        WM_KEYUP | WM_SYSKEYUP if VIRTUAL_KEY(w.0 as u16) == VK_MENU && ALT_COMMAND.replace(false) => {}
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            mouse::hide_tip(h);
            let vk = VIRTUAL_KEY(w.0 as u16);
            // Any key ends a drag; Escape does nothing else.
            if mouse::cancel_drag(h) && vk == VK_ESCAPE {
                return Some(0);
            }
            if vk == VK_ESCAPE && cancel_unresolved(h) {
                return Some(0);
            }
            if vk == VK_ESCAPE && with(|a| a.tab_mut().buf.cancel_change()) == Some(true) {
                invalidate(h);
                return Some(0);
            }
            if vk == VK_ESCAPE && with(|a| a.cancel_paste()) == Some(true) {
                invalidate(h);
                return Some(0);
            }
            if vk == VK_MENU && l.0 & (1 << 30) == 0 {
                ALT_COMMAND.set(false);
            }
            // Suppress the matching Alt release instead of also passing a
            // bound key such as F6 to the system. Other shortcuts stay native.
            if !key(h, vk, m == WM_SYSKEYDOWN) {
                return None;
            }
        }
        // The character of Alt+Backspace, which would only beep.
        WM_SYSCHAR if w.0 == 8 => {}
        WM_CHAR => {
            let high = HIGH.take();
            let c = w.0 as u16;
            if !accepts_character(w) {
                return Some(0);
            }
            INPUT_CHANGE.set(INPUT_CHANGE.get().wrapping_add(1));
            match c {
                8 => act(h, |a| a.push(Cmd::Backspace)),
                13 => act(h, |a| a.push(Cmd::Insert("\n".into(), EditKind::Single))),
                0xD800..=0xDBFF => HIGH.set(with(|a| (a.id(), a.tab().buf.token, c))),
                0xDC00..=0xDFFF => {
                    if let Some((tab, token, first)) = high {
                        if let Ok(s) = String::from_utf16(&[first, c]) {
                            act(h, |a| {
                                if (a.id(), a.tab().buf.token) == (tab, token) {
                                    a.push(Cmd::Insert(s, EditKind::Typing));
                                }
                            });
                        }
                    }
                }
                _ => {
                    if let Ok(s) = String::from_utf16(&[c]) {
                        act(h, |a| a.push(Cmd::Insert(s, EditKind::Typing)));
                    }
                }
            }
        }
        WM_MOUSEWHEEL if mouse::wheel(h, w.0 & 0xFFFF, (w.0 >> 16) as i16, l) => {}
        WM_MOUSEWHEEL => {
            let d = (w.0 >> 16) as i16;
            if w.0 & 8 != 0 {
                thread_local!(static ZOOM_REST: Cell<i32> = const { Cell::new(0) });
                let total = ZOOM_REST.get() + d as i32;
                ZOOM_REST.set(total % 120);
                let steps = total / 120;
                if steps != 0 {
                    zoom(h, steps as f32);
                }
            } else {
                thread_local!(static REST: Cell<i32> = const { Cell::new(0) });
                // Fine-grained wheels and touchpads send parts of a step.
                let total = REST.get() + d as i32 * 3;
                REST.set(total % 120);
                act(h, |a| a.push(Cmd::Scroll(-(total / 120) as i64)));
            }
        }
        WM_MOUSEHWHEEL => act(h, |a| a.tab_mut().view.pan((w.0 >> 16) as i16 as f32 / 2.0)),
        WM_VSCROLL => {
            let c = match SCROLLBAR_COMMAND((w.0 & 0xFFFF) as i32) {
                SB_TOP => Some(Cmd::ScrollTo(0.0)),
                SB_BOTTOM => Some(Cmd::ScrollTo(1.0)),
                SB_LINEUP => Some(Cmd::Scroll(-1)),
                SB_LINEDOWN => Some(Cmd::Scroll(1)),
                SB_PAGEUP => Some(Cmd::Scroll(-30)),
                SB_PAGEDOWN => Some(Cmd::Scroll(30)),
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    let mut s = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
                    let _ = unsafe { GetScrollInfo(h, SB_VERT, &mut s) };
                    Some(Cmd::ScrollTo(s.nTrackPos as f64 / SCROLL as f64))
                }
                _ => None,
            };
            if let Some(c) = c {
                act(h, |a| a.push(c));
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if mouse::down(h, l, m == WM_LBUTTONDBLCLK) => {}
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            if !finish_composition(h) {
                return Some(0);
            }
            let (x, y) = point(l);
            // The find bar lies over no text.
            if with(|a| (y as f32 * 96.0 / a.dpi) < a.head()) != Some(false) {
                return Some(0);
            }
            unsafe {
                let _ = SetFocus(Some(h));
                SetCapture(h);
                if GetCapture() != h {
                    return Some(0);
                }
            }
            act(h, |a| {
                a.selecting = Some(a.id());
                if let Some(point) = a.here().hit(x, y) {
                    a.push(if m == WM_LBUTTONDOWN { Cmd::Click { point, extend: shift() } } else { Cmd::Word(point) });
                }
            });
        }
        WM_MOUSEMOVE => {
            // A tab may have been switched by key while the button is held.
            let selecting = w.0 & 1 != 0 && unsafe { GetCapture() } == h && with(|a| a.selecting == Some(a.id())) == Some(true);
            if !selecting {
                mouse::moved(h, w.0, l);
                return Some(0);
            }
            let (x, y) = point(l);
            act(h, |a| {
                let d = a.here().beyond(y);
                if d != 0 {
                    a.push(Cmd::Scroll(d));
                }
                if let Some(point) = a.here().hit(x, y) {
                    a.push(Cmd::Click { point, extend: true });
                }
            });
        }
        WM_MOUSELEAVE => mouse::left(h),
        WM_CAPTURECHANGED => mouse::lost(h),
        WM_CANCELMODE => {
            mouse::abandon(h);
            return None;
        }
        // Another button ends a drag, and does nothing else.
        WM_RBUTTONDOWN | WM_MBUTTONDOWN if mouse::cancel_drag(h) => QUIET_RIGHT.set(m == WM_RBUTTONDOWN),
        WM_RBUTTONDOWN => {
            QUIET_RIGHT.set(false);
            return None;
        }
        // Unheard by Windows, the release brings no menu.
        WM_RBUTTONUP if QUIET_RIGHT.replace(false) => {}
        WM_MBUTTONDOWN => mouse::middle_down(h, l),
        WM_MBUTTONUP => mouse::middle_up(h, l),
        WM_CONTEXTMENU if mouse::context_menu(h, l) => {}
        WM_LBUTTONUP => {
            if unsafe { GetCapture() } != h || with(|a| a.strip.middle.held().is_none()) != Some(true) {
                return Some(0);
            }
            with(|a| a.selecting = None);
            // Read before the release, which counts as losing the hold; released before
            // the click acts, which may ask something.
            let done = mouse::let_go(l);
            let drop = mouse::take_drop(h, l);
            mouse::release(h);
            mouse::up(h, l, done, drop);
        }
        WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT && w.0 == h.0 as usize => {
            // The text beam over the text only.
            let mut p = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut p);
                let _ = ScreenToClient(h, &mut p);
            }
            let text = with(|a| {
                let y = p.y as f32 * 96.0 / a.dpi;
                y >= a.head() && y < a.size.1 as f32 * 96.0 / a.dpi - STATUS_H
            });
            let shape = if text == Some(false) { IDC_ARROW } else { IDC_IBEAM };
            unsafe { SetCursor(LoadCursorW(None, shape).ok()) };
            return Some(1);
        }
        WM_IME_SETCONTEXT => {
            // We draw the composition ourselves; keep only the candidate window.
            let l = LPARAM(l.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as i32 as isize & 0xFFFF_FFFF));
            return Some(unsafe { DefWindowProcW(h, m, w, l) }.0);
        }
        WM_IME_STARTCOMPOSITION => act(h, start_composition),
        WM_IME_COMPOSITION => composition(h, l.0 as u32),
        WM_IME_ENDCOMPOSITION => act(h, end_composition),
        WM_DROPFILES => {
            let d = HDROP(w.0 as _);
            if d.is_invalid() {
                return Some(0);
            }
            // SAFETY: WM_DROPFILES transfers this HDROP to us. Read it before
            // releasing it exactly once, including when all the reads failed.
            let count = unsafe { DragQueryFileW(d, u32::MAX, None) };
            let files = dropped_paths(count, |i, buf| unsafe { DragQueryFileW(d, i, buf) });
            unsafe { DragFinish(d) };
            accept_drop(h, count, files);
        }
        WM_CLOSE => {
            if finish_before_close(h) {
                act(h, |a| a.quit_asked());
            }
        }
        WM_QUERYENDSESSION => {
            // Signing out must not throw away changes or stop in the middle of a save.
            SIGN_OUT.set(Default::default());
            let unsaved = with(|a| a.unsaved()) != Some(false);
            if unsaved {
                let request = sign_out_request();
                let _ = unsafe { ShutdownBlockReasonCreate(h, w!("還有內容沒有存檔")) };
                // No dialog inside this message: Windows is waiting for the answer to it.
                post(move |a| {
                    if request.upgrade().is_some() {
                        a.session_ending();
                    }
                });
            }
            return Some(!unsaved as isize);
        }
        WM_ENDSESSION => {
            SIGN_OUT.set(Default::default());
            // Windows need not let the message loop run again. Wait only for
            // the session writer, never pump other window messages or dialogs.
            if w.0 != 0 && with(|a| a.finish_sign_out(Duration::from_secs(2))) != Some(true) {
                crate::diagnostics::failure(crate::diagnostics::Stage::Session, None);
            }
            let _ = unsafe { ShutdownBlockReasonDestroy(h) };
        }
        WM_DESTROY => {
            PENDING_SIZE.set(None);
            PENDING_DPI.set(None);
            release_find_font();
            FIND.set(HWND::default());
            // A forced close can skip the normal preparation above.
            with(|a| a.gfx.card.ready_to_close());
            detach();
            unsafe { PostQuitMessage(0) };
        }
        _ => return None,
    }
    Some(0)
}

/// Notes where the time of one message goes, so that a measured stall can be explained.
#[cfg(feature = "bench")]
pub mod trace {
    use std::cell::{Cell, RefCell};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Once, OnceLock};
    use std::time::Instant;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        CreateWaitableTimerExW, GetCurrentProcess, GetCurrentThread, GetProcessTimes, GetSystemTimes,
        GetThreadTimes, SetWaitableTimer, WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, INFINITE,
        TIMER_ALL_ACCESS,
    };
    use windows::Win32::System::WindowsProgramming::QueryThreadCycleTime;
    use crate::process_usage::{own_usage, Submission, Usage};
    use crate::stall::{System, Wakes};
    thread_local! {
        static STEPS: RefCell<Vec<(&'static str, Instant)>> = const { RefCell::new(vec![]) };
        static LABELS: Cell<[u64; 3]> = const { Cell::new([0; 3]) };
        static COPY: Cell<Option<u64>> = const { Cell::new(None) };
        static LONGEST_LABEL: Cell<Option<std::time::Duration>> = const { Cell::new(None) };
    }
    pub fn copy_progress(bytes: u64) {
        COPY.with(|copy| if copy.get().is_none() { copy.set(Some(bytes)) });
    }
    pub fn layout_time(start: Instant) {
        LONGEST_LABEL.with(|max| max.set(max.get().max(Some(start.elapsed()))));
    }
    /// None is the direct DrawText fallback, outside the layout cache.
    pub fn label(reused: Option<bool>) {
        LABELS.with(|t| {
            let mut counts = t.get();
            counts[reused.map_or(2, usize::from)] += 1;
            t.set(counts);
        });
    }
    pub fn take_labels() -> [u64; 3] {
        LABELS.with(Cell::take)
    }
    pub fn mark(name: &'static str) {
        STEPS.with(|s| s.borrow_mut().push((name, Instant::now())));
    }
    static SCANNED: AtomicU64 = AtomicU64::new(0);
    pub fn scanned(bytes: u64) {
        SCANNED.fetch_add(bytes, Ordering::Relaxed);
    }

    /// About two seconds of wakes, far longer than the stalls looked for.
    static WAKES: Wakes<1024> = Wakes::new();

    fn micros(at: Instant) -> u64 {
        static EPOCH: OnceLock<Instant> = OnceLock::new();
        // 0 is for any time before the start, which no wake can cover.
        let epoch = *EPOCH.get_or_init(Instant::now);
        at.checked_duration_since(epoch).map_or(0, |d| d.as_micros() as u64 + 1)
    }

    /// A second thread that only wakes every 2 ms. If it too fell silent during a stall,
    /// the cause was not the UI thread's own work. Started once; ends with the process.
    fn witness() {
        static STARTED: Once = Once::new();
        STARTED.call_once(|| {
            // Does not change the system timer resolution.
            // SAFETY: no security attributes and no name; the handle is checked before use.
            let timer = unsafe {
                CreateWaitableTimerExW(None, PCWSTR::null(), CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0)
            };
            let Ok(timer) = timer else {
                return WAKES.stop();
            };
            // A handle is not Send; only the new thread uses it from here on.
            let raw = timer.0 as usize;
            let run = move || {
                let timer = HANDLE(raw as *mut _);
                // Relative, in units of 100 ns.
                let due = -20_000i64;
                loop {
                    WAKES.record(micros(Instant::now()));
                    // SAFETY: the timer stays open while this loop runs, due lives across
                    // the call, and there is no completion routine or argument.
                    let set = unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) };
                    // SAFETY: the same open timer handle.
                    if set.is_err() || unsafe { WaitForSingleObject(timer, INFINITE) } != WAIT_OBJECT_0 {
                        break;
                    }
                }
                WAKES.stop();
                // SAFETY: this thread owns the handle and does not use it again.
                let _ = unsafe { CloseHandle(timer) };
            };
            if std::thread::Builder::new().spawn(run).is_err() {
                WAKES.stop();
                // SAFETY: the thread never started, so the handle is still ours alone.
                let _ = unsafe { CloseHandle(timer) };
            }
        });
    }

    fn ticks(t: FILETIME) -> u64 {
        (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
    }
    fn cycles() -> Option<u64> {
        let mut n = 0;
        // SAFETY: pseudo handle for this thread and a writable output.
        unsafe { QueryThreadCycleTime(GetCurrentThread(), &mut n) }.ok().map(|_| n)
    }
    pub(crate) fn process_cycles() -> Option<u64> {
        use windows::Win32::System::WindowsProgramming::QueryProcessCycleTime;
        let mut n = 0;
        // SAFETY: pseudo handle for this process and a writable output.
        unsafe { QueryProcessCycleTime(GetCurrentProcess(), &mut n) }.ok().map(|_| n)
    }
    pub(crate) fn key_cpu() -> crate::key_timing::Cpu {
        crate::key_timing::Cpu { process: process_cycles(), ui: cycles(), system: system() }
    }
    fn system() -> Option<System> {
        let [mut idle, mut kernel, mut user] = [FILETIME::default(); 3];
        // SAFETY: three distinct writable outputs.
        unsafe { GetSystemTimes(Some(&mut idle), Some(&mut kernel), Some(&mut user)) }.ok()?;
        // Kernel time already includes idle time.
        Some((ticks(idle), ticks(kernel) + ticks(user)))
    }
    fn process() -> Option<u64> {
        let [mut a, mut b, mut k, mut u] = [FILETIME::default(); 4];
        // SAFETY: pseudo handle for this process, distinct writable outputs.
        unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) }.ok()?;
        Some(ticks(k) + ticks(u))
    }

    #[derive(Default)]
    pub struct Sample {
        cycles: Option<u64>,
        system: Option<System>,
        process: Option<u64>,
        cpu: Option<u64>,
        memory: Option<Usage>,
        scanned: u64,
        syncs: (u64, u64),
    }

    pub fn start() -> Sample {
        witness();
        STEPS.with(|s| s.borrow_mut().clear());
        Submission::clear();
        COPY.with(|copy| copy.set(None));
        LONGEST_LABEL.with(|max| max.set(None));
        now()
    }
    fn now() -> Sample {
        let [mut a, mut b, mut k, mut u] = [FILETIME::default(); 4];
        // SAFETY: pseudo handle for this thread, distinct writable outputs.
        let thread = unsafe { GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut k, &mut u) };
        Sample {
            cycles: cycles(),
            system: system(),
            process: process(),
            cpu: thread.ok().map(|_| ticks(k) + ticks(u)),
            memory: own_usage().ok(),
            scanned: SCANNED.load(Ordering::Relaxed),
            syncs: crate::process_usage::syncs(),
        }
    }
    pub fn report(msg: u32, from: Instant, was: Sample) -> String {
        // Before the other samples, so that their cost is not counted as a gap.
        let gap = WAKES.longest_gap(micros(from), micros(Instant::now()));
        let is = now();
        let mut last = from;
        let steps = STEPS.with(|s| {
            s.borrow().iter().map(|(n, t)| {
                let d = (*t - last).as_secs_f64() * 1e3;
                last = *t;
                format!(" {n} {d:.1}")
            }).collect::<String>()
        });
        let rest = last.elapsed().as_secs_f64() * 1e3;
        let cpu = match is.cpu.zip(was.cpu) {
            Some((end, start)) => format!("{:.1} 毫秒", end.saturating_sub(start) as f64 / 1e4),
            None => "未知".to_string(),
        };
        let memory = match is.memory.zip(was.memory) {
            Some((end, start)) => format!(
                "程序分頁錯誤 {}，工作集變化 {:+.1} MiB",
                end.faults.wrapping_sub(start.faults),
                end.working - start.working
            ),
            None => "程序記憶體未知".to_string(),
        };
        let scanned = is.scanned.wrapping_sub(was.scanned) as f64 / 1048576.0;
        let mut detail = format!("訊息 {msg:#x}：{steps} 其餘 {rest:.1}，畫面執行緒處理器時間 {cpu}，{memory}，完成掃描的常駐檔案 {scanned:.1} MiB");
        let layout = LONGEST_LABEL.with(Cell::get).map(|d| d.as_secs_f64() * 1e3);
        detail.push_str(&crate::process_usage::copy_detail(COPY.with(Cell::get), layout, was.syncs, is.syncs));
        Submission::describe(&mut detail);
        let cycles = was.cycles.zip(is.cycles);
        detail.push_str(&crate::stall::detail(cycles, was.system.zip(is.system), was.process.zip(is.process), gap));
        detail
    }
}
#[cfg(not(feature = "bench"))]
pub mod trace {
    pub fn mark(_: &str) {}
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if ENDING.load(Ordering::Relaxed) {
        if is_input(m) {
            return LRESULT(0);
        }
        if is_composition(m) {
            // SAFETY: the message is passed on as it came.
            return unsafe { DefWindowProcW(h, m, w, l) };
        }
    }
    #[cfg(feature = "bench")]
    let (outer, t) = (DEPTH.replace(DEPTH.get() + 1) == 0, Instant::now());
    note_input(m);
    if is_work(m, w) {
        carry_on();
    }
    #[cfg(feature = "bench")]
    let was = if outer { trace::start() } else { Default::default() };
    let r = handle(h, m, w, l).map_or_else(|| unsafe { DefWindowProcW(h, m, w, l) }, LRESULT);
    #[cfg(feature = "bench")]
    {
        DEPTH.set(DEPTH.get() - 1);
        // Menus and window dragging run their own loop inside one message.
        if outer && !matches!(m, WM_SYSCOMMAND | WM_NCLBUTTONDOWN | WM_COMMAND | WM_CONTEXTMENU) {
            let ms = t.elapsed().as_secs_f32() * 1e3;
            with(|a| {
                // Only credit the matching frame inside its own timed message.
                if let Some(shown) = crate::process_usage::Submission::take_matched() {
                    a.stats.shown = Some(shown);
                }
                if ms > a.stats.stall {
                    a.stats.stall = ms;
                    a.stats.stall_at = trace::report(m, t, was);
                    if let Some(tab) = a.tabs.get(a.active).filter(|tab| tab.buf.state == crate::tab::State::Copying) {
                        let bytes = tab.buf.progress.load(Ordering::Relaxed);
                        a.stats.stall_at.push_str(&format!("，副本已寫入 {bytes}/{} 位元組", tab.buf.source.len()));
                    }
                }
            });
        }
    }
    r
}

/// Clears away old private copies, once and off the UI thread: after the first complete
/// frame, or some seconds after the window if that one does not come.
pub fn tidy_once() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    // Old copies can wait for another run.
    let _ = background::spawn(|| {
        crate::files::tidy();
    });
}

fn terminate_after_panic(report: impl FnOnce()) -> ! {
    // A worker's dialog holds off only that worker. Refuse input before
    // showing it and exit even in builds where a panic would unwind.
    ENDING.store(true, Ordering::Relaxed);
    report();
    std::process::abort()
}

pub fn install_panic_report() {
    std::panic::set_hook(Box::new(|i| terminate_after_panic(|| {
        let (at, logged) = crate::diagnostics::panic_report(i.location());
        let t = wide(panic_text(&at.to_string(), logged));
        // SAFETY: the strings are terminated and live until the dialog closes.
        unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("FastEdit"), PANIC_BOX) };
    })));
}
/// Over everything else: what is typed into a program about to end is lost.
const PANIC_BOX: MESSAGEBOX_STYLE = MESSAGEBOX_STYLE(MB_ICONERROR.0 | MB_TASKMODAL.0 | MB_SETFOREGROUND.0 | MB_TOPMOST.0);
fn panic_text(at: &str, logged: bool) -> String {
    let note = if logged { r"診斷日誌位於 %LOCALAPPDATA%\FastEdit\Logs" } else { "未能寫入診斷日誌" };
    format!("程式發生錯誤，必須關閉。按下「確定」後程式會關閉，若有備份，下次開啟會還原最近一次備份。尚未備份的修改可能遺失。\n\n錯誤位置：{at}\n{note}")
}

/// The main window's, by which a parent finds the window of its child.
pub(crate) const CLASS: &str = "FastEditMain";

pub fn run(mut startup: crate::instance::Start) {
    #[cfg(feature = "bench")]
    crate::boot::mark(crate::boot::At::Ready);
    let result = start(&mut startup);
    // Also cover failed startup and a loop ending without WM_DESTROY.
    release_find_font();
    detach();
    // Release private copies and the session before allowing another
    // process to win the pipe, even if the driver is still starting.
    let card = APP.take().map(|mut app| std::mem::replace(&mut app.gfx.card, Card::off()));
    drop(startup);
    if let Some(card) = card {
        card.finish(Duration::from_secs(3));
    }
    if let Err(e) = result {
        crate::diagnostics::failure(crate::diagnostics::Stage::Start, Some(e.code().0));
        #[cfg(feature = "bench")]
        if automation_startup_error(std::env::args_os().nth(1).as_deref(), &e, crate::bench::automation_error) {
            return;
        }
        message(HWND::default(), &format!("無法啟動\n\n{e}"), MB_ICONERROR);
    }
}

#[cfg(any(test, feature = "bench"))]
fn automation_startup_error(flag: Option<&std::ffi::OsStr>, error: &windows::core::Error, report: impl FnOnce(&str)) -> bool {
    if !flag.is_some_and(|f| f == "--bench" || f == "--bench-start") {
        return false;
    }
    report(&format!("無法啟動（{:#010X}）：{error}", error.code().0));
    true
}

/// GetMessageW uses -1 for failure, even though BOOL treats it as true.
fn should_dispatch(result: BOOL) -> windows::core::Result<bool> {
    match result.0 {
        ..0 => Err(windows::core::Error::from_thread()),
        0 => Ok(false),
        _ => Ok(true),
    }
}

fn start(startup: &mut crate::instance::Start) -> windows::core::Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let name = crate::files::wide(CLASS);
        let class = PCWSTR(name.as_ptr());
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(None, IDI_APPLICATION)?,
            lpszClassName: class,
            ..Default::default()
        });
        let style = WS_OVERLAPPEDWINDOW | WS_VSCROLL | WS_CLIPCHILDREN;
        let (d, menu) = (CW_USEDEFAULT, commands::menus()?);
        // Takes dropped files without DragAcceptFiles, which would load shell32 now.
        let h = menu.into_window(|| {
            CreateWindowExW(WS_EX_ACCEPTFILES, class, w!("FastEdit"), style, d, d, d, d, None, None, Some(inst), None)
        })?;
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Window);
        let edit = CreateWindowExW(WS_EX_CLIENTEDGE, w!("EDIT"), None, WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32), 0, 0, 10, 10, Some(h), None, Some(inst), None)?;
        FIND.set(edit);
        let dpi = GetDpiForWindow(h);
        update_find_font(dpi);
        let mut app = App::new(h, dpi as f32)?;
        let mut r = RECT::default();
        GetClientRect(h, &mut r)?;
        app.size = (r.right as u32, r.bottom as u32);
        // The query supersedes any early messages before App was installed.
        PENDING_SIZE.set(None);
        PENDING_DPI.set(None);
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(h), 1, 530, None);

        #[cfg(feature = "bench")]
        let args: Vec<_> = std::env::args_os().skip(1).collect();
        #[cfg(feature = "bench")]
        let timed = crate::boot::arguments(&args);
        let _ = ShowWindow(h, SW_SHOWDEFAULT);
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Shown);
        let _ = SetFocus(Some(h));
        #[cfg(feature = "bench")]
        let bench = if args.len() == 1 && args[0] == "--bench-window" {
            crate::bench::choose(h);
            true
        } else {
            args.first().is_some_and(|a| a == "--bench") && {
                crate::bench::from_args(&args[1..]);
                true
            }
        };
        #[cfg(feature = "bench")]
        crate::bench::drive(&args);
        let files = std::mem::take(&mut startup.files);
        #[cfg(feature = "bench")]
        let files: Vec<PathBuf> = if bench { files } else { args.iter().map(PathBuf::from).collect() };
        // A timed start names one file among its other words.
        #[cfg(feature = "bench")]
        let files = timed.map_or(files, |f| vec![f.into()]);
        act(h, |a| {
            if startup.primary() {
                a.start_session(files);
            } else {
                // Separate windows and measurements never own the session.
                if !cfg!(feature = "bench") {
                    a.kept = Some("獨立視窗，不記錄工作階段或未儲存的修改".into());
                }
                if let Some(request) = startup.window_request.take() {
                    a.accept_window(request);
                } else {
                    a.open_files(files);
                }
            }
        });
        attach(h);
        let _ = background::spawn(|| {
            std::thread::sleep(Duration::from_secs(5));
            tidy_once();
        });

        let mut m = MSG::default();
        while should_dispatch(GetMessageW(&mut m, None, 0, 0))? {
            // The find box gets its input here and nowhere else.
            if ENDING.load(Ordering::Relaxed) && is_input(m.message) {
                continue;
            }
            // Keys typed in the find box do not reach the main window.
            note_input(m.message);
            // What is done in the find box does not reach the main window either.
            if m.hwnd == edit && is_work(m.message, m.wParam) {
                carry_on();
            }
            if m.hwnd == edit && matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
                if find_key(h, VIRTUAL_KEY(m.wParam.0 as u16), m.message == WM_SYSKEYDOWN, shift, ctrl) {
                    continue;
                }
            }
            route_message(h, &m, |m| { let _ = TranslateMessage(m); }, |m| { DispatchMessageW(m); });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_positive_get_message_results_dispatch_a_message() {
        assert!(should_dispatch(BOOL(1)).unwrap());
        assert!(!should_dispatch(BOOL(0)).unwrap());
        // SAFETY: GetMessageW would set this thread's own last error.
        unsafe { SetLastError(ERROR_INVALID_WINDOW_HANDLE) };
        assert_eq!(should_dispatch(BOOL(-1)).unwrap_err().code(), ERROR_INVALID_WINDOW_HANDLE.to_hresult());
    }

    #[test]
    fn resolving_the_optional_owner_dialog_loads_the_system_library_once() {
        let first = task_dialog().map(|f| f as usize);
        assert_eq!(task_dialog().map(|f| f as usize), first);
        assert_eq!(DIALOG_LOADS.load(Ordering::Relaxed), 1);
    }

    #[cfg(feature = "bench")]
    #[test]
    fn a_benchmark_picker_does_not_nest_inside_a_dialog() {
        let _dialog = DialogGuard::enter().unwrap();
        assert!(pick_file(HWND::default()).is_none());
        assert!(pick_folder(HWND::default()).is_none());
        assert!(dialog_open());
    }

    #[test]
    fn missing_window_message_arguments_are_ignored() {
        let h = HWND::default();
        assert_eq!(handle(h, WM_DPICHANGED, WPARAM(144), LPARAM(0)), Some(0));
        #[cfg(feature = "bench")]
        assert_eq!(handle(h, WM_GETMINMAXINFO, WPARAM(0), LPARAM(0)), Some(0));
    }

    #[test]
    fn clipboard_checks_the_sequence_before_offering_the_block() {
        for (expected, current, allowed) in [(Some(1), 1, true), (Some(1), 2, false), (Some(1), 0, false), (Some(0), 0, false), (None, 0, true)] {
            let mut offered = false;
            let result = write_if_current(expected, || current, || {
                offered = true;
                true
            });
            assert_eq!(offered, allowed);
            assert_eq!(result, if allowed { ClipboardWrite::Done } else { ClipboardWrite::Changed });
        }
        assert_eq!(write_if_current(None, || panic!("foreground write"), || false), ClipboardWrite::Failed);
    }

    #[test]
    fn clipboard_capacity_counts_bytes_before_copying_complete_units() {
        assert_eq!(paste_capacity(0), None);
        assert_eq!(paste_capacity(1), None);
        assert_eq!(paste_capacity(2), Some(1));
        assert_eq!(paste_capacity(PASTE_MAX), Some(PASTE_MAX / 2));
        assert_eq!(paste_capacity(PASTE_MAX + 1), None);
        assert_eq!(paste_capacity(usize::MAX), None);
    }

    #[test]
    fn clipboard_text_without_a_terminator_is_rejected_and_unlocked() {
        // SAFETY: this test owns the whole movable block. Fill every byte,
        // including any alignment padding. No system clipboard calls.
        unsafe {
            let block = GlobalAlloc(GHND, 16).unwrap();
            let address = GlobalLock(block);
            assert!(!address.is_null());
            std::ptr::write_bytes(address.cast::<u8>(), 0x41, GlobalSize(block));
            let _ = GlobalUnlock(block);
            let contents = paste_block(block);
            let locks = GlobalFlags(block) & 0xff;
            let _ = GlobalFree(Some(block));
            assert_eq!(locks, 0);
            assert!(contents.is_none());
        }
    }

    #[test]
    fn clipboard_failure_frees_the_block_and_paste_stops_at_nul() {
        // Synthetic HGLOBAL only. Never open or replace the real clipboard.
        let mut offered = HGLOBAL::default();
        let mut released = HGLOBAL::default();
        let text: Vec<u16> = "甲😀\0tail".encode_utf16().collect();
        let accepted = offer_text_with(&text, |m| {
            offered = m;
            // SAFETY: the callback receives the live, unlocked block to inspect.
            unsafe {
                assert_eq!(GlobalFlags(m) & 0xff, 0);
                assert!(GlobalSize(m) >= (text.len() + 1) * 2);
                assert_eq!(paste_block(m).unwrap(), "甲😀".encode_utf16().collect::<Vec<_>>());
                assert_eq!(GlobalFlags(m) & 0xff, 0);
            }
            false
        }, |m| {
            released = m;
            // SAFETY: the rejected block is still ours and must not be locked.
            unsafe {
                assert_eq!(GlobalFlags(m) & 0xff, 0);
                let _ = GlobalFree(Some(m));
            }
        });
        assert!(!accepted && !offered.is_invalid());
        assert_eq!(released, offered);
    }

    #[test]
    fn a_drop_ignores_failed_and_incomplete_reads_but_keeps_the_other_paths() {
        let good: Vec<u16> = r"C:\FastEdit-test\甲.txt".encode_utf16().collect();
        let paths = dropped_paths(6, |index, buf| {
            let len = good.len() as u32;
            match (index, buf) {
                (0, None) => 0,
                (1, None) => u32::MAX,
                (_, None) => len,
                (2, Some(_)) => 0,
                (3, Some(_)) => len - 1,
                (4, Some(buf)) => {
                    buf[..good.len()].copy_from_slice(&good);
                    buf[0] = 0;
                    buf[good.len()] = 0;
                    len
                }
                (5, Some(buf)) => {
                    buf[..good.len()].copy_from_slice(&good);
                    buf[good.len()] = 0;
                    len
                }
                _ => panic!("invalid length should not be fetched"),
            }
        });
        assert_eq!(paths, vec![path_of(&good)]);
    }

    // The flag itself is never set here: tests run side by side.
    #[test]
    fn what_the_person_does_is_input_and_the_rest_is_not() {
        for m in [
            WM_KEYDOWN, WM_KEYUP, WM_CHAR, WM_SYSKEYDOWN, WM_SYSCHAR, WM_UNICHAR, WM_MOUSEMOVE, WM_LBUTTONDOWN,
            WM_LBUTTONUP, WM_RBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEWHEEL, WM_MOUSEHWHEEL, WM_XBUTTONDOWN,
            WM_NCLBUTTONDOWN, WM_NCRBUTTONUP, WM_NCMBUTTONDBLCLK, WM_NCXBUTTONDOWN, WM_IME_CHAR, WM_COMMAND,
            WM_SYSCOMMAND, WM_CLOSE, WM_DROPFILES, WM_CONTEXTMENU, WM_VSCROLL, WM_HSCROLL,
        ] {
            assert!(is_input(m), "{m:#x}");
        }
        for m in [
            WM_PAINT, WM_ERASEBKGND, WM_TIMER, WM_APP, WM_SIZE, WM_SETFOCUS, WM_KILLFOCUS, WM_DESTROY, WM_QUIT,
            WM_NCHITTEST, WM_NCPAINT, WM_NCMOUSEMOVE, WM_SETCURSOR, WM_QUERYENDSESSION, WM_ENDSESSION,
            WM_IME_STARTCOMPOSITION, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_ENTERMENULOOP,
        ] {
            assert!(!is_input(m), "{m:#x}");
        }
        for m in [WM_IME_STARTCOMPOSITION, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION] {
            assert!(is_composition(m));
        }
        assert!(!is_composition(WM_IME_CHAR) && !is_composition(WM_CHAR));
    }
}
