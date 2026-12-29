//! The unit and integration binaries all use one real endpoint per
//! session. Contenders spawned as part of a test run under its guard.
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::sync::{Mutex, MutexGuard};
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

pub fn acquire() -> Guard {
    acquire_for(30_000).expect("another FastEdit endpoint test still owns the test mutex")
}

pub fn acquire_for(milliseconds: u32) -> Option<Guard> {
    let local = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let name = w!("Local\\FastEdit.Test.Pipe");
    let access = MUTEX_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE;
    // SAFETY: static terminated name, no inherited handle. A successful
    // call returns an owned kernel handle, closed even if waiting fails.
    let mutex = unsafe { CreateMutexExW(None, name, 0, access.0) }.expect("creating the endpoint test mutex");
    let handle = unsafe { OwnedHandle::from_raw_handle(mutex.0) };
    // SAFETY: the owned handle remains alive for the whole wait.
    match unsafe { WaitForSingleObject(mutex, milliseconds) } {
        WAIT_OBJECT_0 | WAIT_ABANDONED => Some(Guard { _local: local, handle }),
        WAIT_TIMEOUT => None,
        _ => panic!("waiting for the endpoint test mutex failed"),
    }
}
