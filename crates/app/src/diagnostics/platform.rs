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
                if rx.recv_timeout(budget.saturating_sub(start.elapsed())).is_err() {
                    MISSED.store(true, Ordering::Relaxed);
                }
                return;
            }
            Err(TrySendError::Disconnected(_)) => break,
            Err(TrySendError::Full(t)) => task = t,
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    MISSED.store(true, Ordering::Relaxed);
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

// Diagnostic tests change process-wide hooks. The parent must be able to
// time out even when a child hangs before printing the success marker.
#[cfg(test)]
pub(crate) fn test_output(command: &mut std::process::Command, timeout_ms: u32) -> std::io::Result<std::process::Output> {
    use std::io::{self, Read};
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::WaitForSingleObject;
    let area = crate::session::tests::Area::new();
    let path = area.0.join("diagnostic-test-output");
    // Avoid pipe backpressure, even if the test runner emits a long failure.
    let file = std::fs::File::create_new(&path)?;
    command.stdout(file).stdin(std::process::Stdio::null());
    let mut child = command.spawn()?;
    command.stdout(std::process::Stdio::inherit());
    // SAFETY: child owns this handle until after both bounded waits.
    let handle = HANDLE(child.as_raw_handle());
    let result = unsafe { WaitForSingleObject(handle, timeout_ms) };
    if result != WAIT_OBJECT_0 {
        let why = if result == WAIT_TIMEOUT { io::ErrorKind::TimedOut.into() } else { io::Error::last_os_error() };
        if child.try_wait()?.is_none() {
            if let Err(e) = child.kill() {
                if child.try_wait()?.is_none() { return Err(e); }
            }
            if unsafe { WaitForSingleObject(handle, 5000) } != WAIT_OBJECT_0 {
                return Err(io::Error::other("未能確認診斷測試子行程已結束"));
            }
            child.wait()?;
        }
        return Err(why);
    }
    let status = child.wait()?;
    let mut stdout = Vec::new();
    std::fs::File::open(path)?.take(1024 * 1024 + 1).read_to_end(&mut stdout)?;
    if stdout.len() > 1024 * 1024 { return Err(io::ErrorKind::FileTooLarge.into()) }
    Ok(std::process::Output { status, stdout, stderr: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

    // A regression to blocking send or receive must fail the test even if
    // no one at the other end of the simulated writer ever makes progress.
    fn bounded_call(f: impl FnOnce() + Send + 'static) -> Duration {
        let (done, rx) = sync_channel(1);
        let worker = std::thread::spawn(move || {
            let start = Instant::now();
            f();
            done.send(start.elapsed()).unwrap();
        });
        let elapsed = rx.recv_timeout(Duration::from_secs(5)).expect("diagnostics stalled");
        worker.join().unwrap();
        elapsed
    }

    #[test]
    fn the_parent_recovers_a_test_child_that_never_signals_completion() {
        const ARGS: [&str; 3] = [
            "--exact", "diagnostics::platform::tests::the_parent_recovers_a_test_child_that_never_signals_completion",
            "--test-threads=1",
        ];
        if std::env::args_os().skip(1).eq(ARGS) {
            std::thread::sleep(Duration::from_secs(5));
            return;
        }
        let error = test_output(std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS), 100).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn an_acknowledged_flush_leaves_only_complete_events_without_a_missed_notice() {
        const ARGS: [&str; 4] = [
            "--exact", "diagnostics::platform::tests::an_acknowledged_flush_leaves_only_complete_events_without_a_missed_notice",
            "--test-threads=1", "--nocapture",
        ];
        const DONE: &str = "diagnostic flush verified";
        if !std::env::args_os().skip(1).eq(ARGS) {
            let result = test_output(std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS), 30_000).unwrap();
            assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains(DONE));
            return;
        }
        let area = crate::session::tests::Area::new();
        store::TEST_LOG_BASE.set(area.0.clone()).unwrap();
        for code in [5, 32, 112] {
            failure(Stage::Save, Some(code));
        }
        finish();
        assert!(!missed());
        let mut logs = String::new();
        for item in std::fs::read_dir(area.0.join("FastEdit").join("Logs")).unwrap() {
            let text = std::fs::read_to_string(item.unwrap().path()).unwrap();
            assert!(text.starts_with("FastEdit log v1 error-") && text.ends_with('\n'));
            logs.push_str(&text);
        }
        assert_eq!(logs.matches(" stage=Save ").count(), 3);
        for code in [5, 32, 112] {
            assert_eq!(logs.matches(&format!("code=0x{code:08X}")).count(), 1);
        }
        println!("{DONE}");
    }

    #[test]
    fn a_stalled_writer_never_blocks_reporting_or_shutdown() {
        // WRITER, MISSED and the test log directory are process-wide.
        const ARGS: [&str; 4] = [
            "--exact", "diagnostics::platform::tests::a_stalled_writer_never_blocks_reporting_or_shutdown",
            "--test-threads=1", "--nocapture",
        ];
        const DONE: &str = "stalled diagnostics verified";
        if !std::env::args_os().skip(1).eq(ARGS) {
            let result = test_output(std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS), 30_000).unwrap();
            assert!(result.status.success() && String::from_utf8_lossy(&result.stdout).contains(DONE));
            return;
        }

        let area = crate::session::tests::Area::new();
        store::TEST_LOG_BASE.set(area.0.clone()).unwrap();
        let (tx, tasks) = sync_channel(32);
        assert!(WRITER.set(tx).is_ok());
        for code in 0..32 {
            failure(Stage::Read, Some(code));
        }
        assert!(!missed());
        bounded_call(|| failure(Stage::Save, None));
        assert!(missed());

        // No room even for the flush request. Keep the whole original queue.
        let budget = Duration::from_secs(1);
        MISSED.store(false, Ordering::Relaxed);
        assert!(bounded_call(finish) >= budget);
        assert!(missed());
        for code in 0..32 {
            let Ok(Task::Write(record)) = tasks.try_recv() else { panic!("lost queued diagnostic") };
            assert_eq!((record.stage, record.error), (Stage::Read, Some(code)));
        }
        assert!(matches!(tasks.try_recv(), Err(TryRecvError::Empty)));

        // The next flush fits, but no acknowledgement arrives before its deadline.
        MISSED.store(false, Ordering::Relaxed);
        assert!(bounded_call(finish) >= budget);
        let Ok(Task::Flush(ack)) = tasks.try_recv() else { panic!("missing flush") };
        assert!(matches!(ack.try_send(()), Err(TrySendError::Disconnected(()))));
        assert!(missed());
        drop(tasks);
        MISSED.store(false, Ordering::Relaxed);
        bounded_call(finish);
        assert!(missed());
        assert_eq!(std::fs::read_dir(&area.0).unwrap().count(), 0);
        println!("{DONE}");
    }
}
