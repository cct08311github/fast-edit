//! Last chance for a native exception which reaches the Windows top-level
//! filter. Do not unwind, format, open files or take locks in the filter.
//! A pre-started worker owns all disk work, with a bounded wait on failure.
use super::{image, utc, Record, Stack, Stage};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicU8, Ordering};
use std::sync::OnceLock;
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{
        Diagnostics::Debug::{SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, LPTOP_LEVEL_EXCEPTION_FILTER},
        SystemInformation::GetTickCount64,
        Threading::{CreateEventW, SetEvent, Sleep, WaitForSingleObject, INFINITE},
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
    #[cfg(test)]
    contended: Event,
    image: Option<(usize, u32)>,
    slot: AtomicU8,
    code: AtomicI32,
    offset: AtomicU32,
}

static SIGNALS: OnceLock<Signals> = OnceLock::new();
static PREVIOUS: OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER> = OnceLock::new();
const OUTSIDE: u32 = u32::MAX;

const FREE: u8 = 0;
const BUSY: u8 = 1;
const LATE: u8 = 2;

impl Signals {
    fn new() -> io::Result<Self> {
        Ok(Self {
            registered: Event::new(true)?, wake: Event::new(false)?, done: Event::new(false)?,
            #[cfg(test)]
            contended: Event::new(false)?,
            image: image(), slot: AtomicU8::new(FREE),
            code: AtomicI32::new(0), offset: AtomicU32::new(OUTSIDE),
        })
    }

    fn notify(&self, code: i32, pc: usize, timeout: u32) -> bool {
        match self.slot.swap(BUSY, Ordering::AcqRel) {
            BUSY => {
                // Returning to the OS could terminate the process before
                // the first fault is recorded. Never consume its auto-reset
                // acknowledgement or block indefinitely on a recursive fault.
                #[cfg(test)]
                self.contended.signal();
                // SAFETY: both calls take no handles, buffers or pointers.
                unsafe {
                    let start = GetTickCount64();
                    while self.slot.load(Ordering::Acquire) == BUSY && GetTickCount64().wrapping_sub(start) < u64::from(timeout) {
                        Sleep(1);
                    }
                }
                return false;
            }
            // Only the new owner may consume a late acknowledgement.
            LATE if !self.done.wait(0) => {
                self.slot.store(LATE, Ordering::Release);
                return false;
            }
            _ => {}
        }
        let offset = self.image.and_then(|(base, size)| super::super::rva(base, size, pc));
        self.code.store(code, Ordering::Relaxed);
        self.offset.store(offset.unwrap_or(OUTSIDE), Ordering::Release);
        // The previous filter may continue execution. Reuse the slot only
        // after the worker acknowledged it: a timeout cannot acknowledge
        // some later event and cause its data to be overwritten.
        let sent = self.wake.signal();
        let finished = sent && self.done.wait(timeout);
        self.slot.store(if sent && !finished { LATE } else { FREE }, Ordering::Release);
        finished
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
            if crate::files::store::diagnostic(&record).is_err() {
                super::MISSED.store(true, Ordering::Relaxed);
            }
            self.done.signal();
        }
    }
}

// SetUnhandledExceptionFilter makes our filter live before returning the
// previous one. Reserve part of the logging budget for that short gap.
fn registration_budget(previous: &OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER>, wait: impl FnOnce(u32) -> bool) -> u32 {
    if previous.get().is_some() { 1000 } else if wait(250) { 750 } else { 0 }
}

/// The original exception argument must remain valid for the prior filter.
unsafe fn delegate(previous: &OnceLock<LPTOP_LEVEL_EXCEPTION_FILTER>, info: *const EXCEPTION_POINTERS) -> i32 {
    // Re-read after the wait, even if logging timed out.
    if let Some(Some(filter)) = previous.get() {
        // SAFETY: the prior filter receives Windows' original argument.
        return unsafe { filter(info) };
    }
    EXCEPTION_CONTINUE_SEARCH
}

unsafe extern "system" fn unhandled(info: *const EXCEPTION_POINTERS) -> i32 {
    // SAFETY: Windows supplies the two exception structures for this call
    // only. Never keep their pointers or read registers, arguments or memory.
    let record = unsafe { info.as_ref().and_then(|p| p.ExceptionRecord.as_ref()) };
    if let Some(s) = SIGNALS.get() {
        let budget = registration_budget(&PREVIOUS, |ms| s.registered.wait(ms));
        let logged = record.is_some_and(|r| {
            budget != 0 && s.notify(r.ExceptionCode.0, r.ExceptionAddress as usize, budget)
        });
        if !logged { super::MISSED.store(true, Ordering::Relaxed) }
    }
    // SAFETY: the original exception argument is valid until this filter returns.
    unsafe { delegate(&PREVIOUS, info) }
}

/// Called once, for the editor process only. A failed setup leaves the
/// original exception policy alone and cannot prevent opening documents.
pub fn install() -> io::Result<()> {
    SIGNALS.set(Signals::new()?).map_err(|_| io::ErrorKind::AlreadyExists)?;
    let s = SIGNALS.get().ok_or(io::ErrorKind::NotFound)?;
    crate::background::spawn(move || s.record())?;
    // SAFETY: both the filter and its signals live until process exit.
    let previous = unsafe { SetUnhandledExceptionFilter(Some(unhandled)) };
    let _ = PREVIOUS.set(previous);
    s.registered.signal();
    Ok(())
}

#[test]
fn registration_only_waits_for_the_gap_before_the_previous_filter_is_known() {
    // Local registration state only. Never install a process filter or raise an exception.
    unsafe extern "system" fn previous(info: *const EXCEPTION_POINTERS) -> i32 {
        if info.is_null() { 11 } else { 12 }
    }
    let slot = OnceLock::<LPTOP_LEVEL_EXCEPTION_FILTER>::new();
    let info = EXCEPTION_POINTERS::default();
    assert_eq!(registration_budget(&slot, |ms| { assert_eq!(ms, 250); false }), 0);
    // SAFETY: the local filter only examines whether the supplied pointer is null.
    assert_eq!(unsafe { delegate(&slot, &info) }, EXCEPTION_CONTINUE_SEARCH);
    assert_eq!(registration_budget(&slot, |ms| {
        assert_eq!(ms, 250);
        slot.set(Some(previous)).unwrap();
        true
    }), 750);
    assert_eq!(unsafe { delegate(&slot, &info) }, 12);
    assert_eq!(registration_budget(&slot, |_| panic!("already registered")), 1000);
    assert_eq!(unsafe { delegate(&slot, std::ptr::null()) }, 11);
    let none = OnceLock::new();
    none.set(None).unwrap();
    assert_eq!(registration_budget(&none, |_| panic!("registered without a predecessor")), 1000);
    assert_eq!(unsafe { delegate(&none, &info) }, EXCEPTION_CONTINUE_SEARCH);
}

#[test]
fn a_second_fault_gives_the_first_time_to_finish_without_stealing_its_signal() {
    let s = Signals::new().unwrap();
    s.slot.store(BUSY, Ordering::Release);
    assert!(s.done.signal());
    // Even if the owner cannot run, the second filter must return.
    assert!(!s.notify(2, 0, 1));
    assert!(s.contended.wait(0));
    assert_eq!(s.slot.load(Ordering::Acquire), BUSY);
    assert!(s.done.wait(0));
    assert!(!s.wake.wait(0));
    std::thread::scope(|scope| {
        let other = scope.spawn(|| s.notify(3, 0, 5000));
        // Wait for the second thread to enter its wait, then let the
        // first filter complete. No second write may start in this slot.
        assert!(s.contended.wait(5000));
        assert!(!other.is_finished());
        assert!(s.done.signal());
        s.slot.store(FREE, Ordering::Release);
        assert!(!other.join().unwrap());
        assert!(s.done.wait(0));
        assert!(!s.wake.wait(0));
    });
}

#[test]
fn an_overdue_write_cannot_acknowledge_a_later_exception_or_disable_reporting() {
    let s = Signals::new().unwrap();
    // No worker yet. The first event has timed out but still owns the data.
    assert!(!s.notify(1, 0, 0));
    assert!(s.wake.wait(0));
    assert!(!s.notify(2, 0, 0));
    assert!(!s.wake.wait(0));
    assert_eq!(s.code.load(Ordering::Relaxed), 1);
    assert!(s.done.signal());
    // A late signal is consumed before sending 3, never mistaken for its reply.
    assert!(!s.notify(3, 0, 0));
    assert!(s.wake.wait(0));
    assert_eq!(s.code.load(Ordering::Relaxed), 3);
    assert!(s.done.signal());
    std::thread::scope(|scope| {
        scope.spawn(|| {
            assert!(s.wake.wait(5000));
            assert_eq!(s.code.load(Ordering::Relaxed), 4);
            assert!(!s.notify(5, 0, 0));
            assert!(s.done.signal());
        });
        assert!(s.notify(4, 0, 5000));
        assert_eq!(s.slot.load(Ordering::Acquire), FREE);
        assert_eq!(s.code.load(Ordering::Relaxed), 4);
    });
}
