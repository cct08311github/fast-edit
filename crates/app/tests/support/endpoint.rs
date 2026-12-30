//! The unit and integration binaries all use one real endpoint per
//! session. Contenders spawned as part of a test run under its guard.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{CreateMutexExW, ReleaseMutex, WaitForSingleObject, MUTEX_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE};

static SERIAL: Mutex<()> = Mutex::new(());

pub struct Guard {
    // Also makes the guard thread-bound, as required by ReleaseMutex.
    _local: MutexGuard<'static, ()>,
    handle: OwnedHandle,
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: this thread acquired the mutex and still owns the handle.
        let released = unsafe { ReleaseMutex(HANDLE(self.handle.as_raw_handle())) };
        if !std::thread::panicking() {
            released.unwrap();
        }
    }
}

// One process can hold the endpoint for all eight 12-second phases
// of session_race plus process startup and cleanup. This doesn't
// extend the deadlines for the operations under test.
pub const WAIT_MS: u32 = 150_000;

pub fn acquire() -> Guard {
    acquire_for(WAIT_MS).expect("another FastEdit endpoint test still owns the test mutex")
}

pub fn acquire_for(milliseconds: u32) -> Option<Guard> {
    let deadline = Instant::now() + Duration::from_millis(milliseconds.into());
    let local = loop {
        match SERIAL.try_lock() {
            Ok(guard) => break guard,
            Err(TryLockError::Poisoned(e)) => break e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let left = deadline.checked_duration_since(Instant::now())?;
                std::thread::sleep(left.min(Duration::from_millis(10)));
            }
        }
    };
    let name = w!("Local\\FastEdit.Test.Pipe");
    let access = MUTEX_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE;
    // SAFETY: static terminated name, no inherited handle. A successful
    // call returns an owned kernel handle, closed even if waiting fails.
    let mutex = unsafe { CreateMutexExW(None, name, 0, access.0) }.expect("creating the endpoint test mutex");
    let handle = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    let left = deadline.saturating_duration_since(Instant::now()).as_millis() as u32;
    // SAFETY: the owned handle remains alive for the whole wait.
    match unsafe { WaitForSingleObject(mutex, left) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Guard { _local: local, handle }),
        WAIT_TIMEOUT => None,
        _ => panic!("waiting for the endpoint test mutex failed"),
    }
}
