//! Capture on the failing thread, write normal errors off the UI thread.
mod native;
use super::{Record, Stack, Stage, FRAMES};
use crate::files::store;
use std::panic::Location;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender, TrySendError};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::Win32::System::{
    Diagnostics::Debug::RtlCaptureStackBackTrace, LibraryLoader::GetModuleHandleW,
    ProcessStatus::{K32GetModuleInformation, MODULEINFO}, SystemInformation::GetSystemTime, Threading::GetCurrentProcess,
};

fn utc() -> [u16; 7] {
    // SAFETY: returns the system clock by value.
    let t = unsafe { GetSystemTime() };
    [t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds]
}

fn image() -> Option<(usize, u32)> {
    let mut info = MODULEINFO::default();
    // SAFETY: the main module stays loaded for the lifetime of the process.
    // The output is writable and has exactly the supplied size.
    unsafe {
        let module = GetModuleHandleW(None).ok()?;
        K32GetModuleInformation(GetCurrentProcess(), module, &mut info, size_of::<MODULEINFO>() as u32)
            .as_bool().then_some((info.lpBaseOfDll as usize, info.SizeOfImage))
    }
}

fn capture(stage: Stage, code: Option<i32>, site: Option<&Location<'_>>) -> Record {
    let stack = image().map(|(base, size)| {
        let mut pcs = [std::ptr::null_mut(); 2 * FRAMES];
        // SAFETY: the binding supplies the length of this local array. Return
        // addresses are filtered as numbers only, never dereferenced.
        let n = unsafe { RtlCaptureStackBackTrace(1, &mut pcs, None) };
        Stack::in_image(base, size, pcs.into_iter().take(n as usize).map(|p| p as usize))
    }).unwrap_or_default();
    Record::new(utc(), stage, code, site, stack)
}

enum Task {
    Write(Record),
    Flush(SyncSender<()>),
}

static WRITER: OnceLock<SyncSender<Task>> = OnceLock::new();
static MISSED: AtomicBool = AtomicBool::new(false);

pub fn install_native() {
    if native::install().is_err() {
        MISSED.store(true, Ordering::Relaxed);
    }
}

pub fn missed() -> bool {
    MISSED.load(Ordering::Relaxed)
}

fn writer() -> Option<SyncSender<Task>> {
    let (tx, rx) = sync_channel(32);
    crate::background::spawn(move || {
        while let Ok(task) = rx.recv() {
            match task {
                Task::Write(record) => {
                    if store::diagnostic(&record).is_err() {
                        MISSED.store(true, Ordering::Relaxed);
                    }
                }
                Task::Flush(done) => { let _ = done.try_send(()); }
            }
        }
    }).ok()?;
    Some(tx)
}

/// A full queue or failed diagnostic must not interfere with the operation
/// or hide its normal message. Test harnesses never log to the actual profile.
#[track_caller]
pub fn failure(stage: Stage, code: Option<i32>) {
    #[cfg(test)]
    super::SEEN.with_borrow_mut(|seen| seen.push(stage));
    #[cfg(test)]
    if store::TEST_LOG_BASE.get().is_none() { return }
    if WRITER.get().is_none() {
        // Resource exhaustion must not permanently disable later logging.
        // If another caller won, our spare sender drops and its worker exits.
        if let Some(tx) = writer() {
            let _ = WRITER.set(tx);
        }
    }
    let site = Location::caller();
    if WRITER.get().is_none_or(|tx| tx.try_send(Task::Write(capture(stage, code, Some(site)))).is_err()) {
        MISSED.store(true, Ordering::Relaxed);
    }
}

pub fn finish() {
    let Some(tx) = WRITER.get() else { return };
    let (done, rx) = sync_channel(1);
    let mut task = Task::Flush(done);
    let start = Instant::now();
    let budget = Duration::from_secs(1);
    // Only after the window closes. Allow an already full queue to drain.
    while start.elapsed() < budget {
        match tx.try_send(task) {
            Ok(()) => {
                let _ = rx.recv_timeout(budget.saturating_sub(start.elapsed()));
                return;
            }
            Err(TrySendError::Disconnected(_)) => return,
            Err(TrySendError::Full(t)) => task = t,
        }
        std::thread::sleep(Duration::from_millis(2));
    }
}

/// A release panic aborts without draining queues. Write this one directly,
/// even if the background writer is the failing thread.
pub fn panic_report(site: Option<&Location<'_>>) -> (String, bool) {
    let record = capture(Stage::Panic, None, site);
    let at = record.location();
    let logged = store::diagnostic(&record).is_ok();
    // Preserve the first legacy location and never replace an existing file.
    let _ = store::record_crash(&at);
    (at, logged)
}
