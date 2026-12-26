//! Last chance for a native exception which reaches the Windows top-level
//! filter. Do not unwind, format, open files or take locks in the filter.
//! A pre-started worker owns all disk work, with a bounded wait on failure.
use super::{image, utc, Record, Stack, Stage};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::OnceLock;
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{
        Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER},
        Threading::{CreateEventW, SetEvent, WaitForSingleObject, INFINITE},
    },
};

struct Event(OwnedHandle);

impl Event {
    fn new(manual_reset: bool) -> io::Result<Self> {
        // SAFETY: unnamed, non-inheritable event. Transfer the new handle
        // exactly once and keep it alive for the lifetime of the filter.
        let h = unsafe { CreateEventW(None, manual_reset, false, None)? };
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h.0) }))
    }

    fn signal(&self) -> bool {
        // SAFETY: this handle belongs to a live event.
        unsafe { SetEvent(HANDLE(self.0.as_raw_handle())).is_ok() }
    }

    fn wait(&self, ms: u32) -> bool {
        // SAFETY: the event remains live until the wait returns.
        unsafe { WaitForSingleObject(HANDLE(self.0.as_raw_handle()), ms) == WAIT_OBJECT_0 }
    }
}

struct Signals {
    registered: Event,
    wake: Event,
    done: Event,
    image: Option<(usize, u32)>,
    claimed: AtomicBool,
    code: AtomicI32,
    offset: AtomicU32,
}

static SIGNALS: OnceLock<Signals> = OnceLock::new();
static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();
const OUTSIDE: u32 = u32::MAX;

impl Signals {
    fn notify(&self, code: i32, pc: usize, timeout: u32) {
        if self.claimed.swap(true, Ordering::Acquire) { return }
        let offset = self.image.and_then(|(base, size)| super::super::rva(base, size, pc));
        self.code.store(code, Ordering::Relaxed);
        self.offset.store(offset.unwrap_or(OUTSIDE), Ordering::Release);
        // The previous filter may continue execution. Reuse the slot only
        // after the worker acknowledged it: a timeout cannot acknowledge
        // some later event and cause its data to be overwritten.
        if !self.wake.signal() || self.done.wait(timeout) {
            self.claimed.store(false, Ordering::Release);
        }
    }

    fn record(&self) {
        while self.wake.wait(INFINITE) {
            let offset = self.offset.load(Ordering::Acquire);
            let mut stack = Stack::default();
            if offset != OUTSIDE {
                stack.rvas[0] = offset;
                stack.len = 1;
            }
            let code = self.code.load(Ordering::Relaxed);
            let record = Record::new(utc(), Stage::Exception, Some(code), None, stack);
            let _ = crate::files::store::diagnostic(&record);
            self.done.signal();
        }
    }
}

unsafe extern "system" fn unhandled(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows supplies the two exception structures for this call
    // only. Never keep their pointers or read registers, arguments or memory.
    let record = unsafe { info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) };
    if let Some(s) = SIGNALS.get() {
        // SetUnhandledExceptionFilter returns the old function only after
        // ours is live. A concurrent fault can arrive in that short gap.
        let budget = if PREVIOUS.get().is_some() {
            1000
        } else if s.registered.wait(250) {
            750
        } else {
            0
        };
        if let Some(r) = record.filter(|_| budget != 0) {
            s.notify(r.ExceptionCode.0, r.ExceptionAddress as usize, budget);
        }
    }
    // Never mask the fault or resume execution. Keep the existing policy.
    if let Some(Some(previous)) = PREVIOUS.get() {
        // SAFETY: chain the system-provided prior filter with its original argument.
        return unsafe { previous(info) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

/// Called once, for the editor process only. A failed setup leaves the
/// original exception policy alone and cannot prevent opening documents.
pub fn install() -> io::Result<()> {
    let signals = Signals {
        registered: Event::new(true)?, wake: Event::new(false)?, done: Event::new(false)?,
        image: image(), claimed: AtomicBool::new(false),
        code: AtomicI32::new(0), offset: AtomicU32::new(OUTSIDE),
    };
    SIGNALS.set(signals).map_err(|_| io::ErrorKind::AlreadyExists)?;
    let s = SIGNALS.get().ok_or(io::ErrorKind::NotFound)?;
    crate::background::spawn(move || s.record())?;
    // SAFETY: both the filter and its signals live until process exit.
    let previous = unsafe { SetUnhandledExceptionFilter(Some(unhandled)) };
    let _ = PREVIOUS.set(previous);
    s.registered.signal();
    Ok(())
}
