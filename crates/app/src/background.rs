//! Every thread the program starts goes through here, so that a system that can give no
//! more of them leaves the program running and the documents in it. Opening and indexing
//! files wait in line, at most four at once for one drive or share.
use fastedit_core::pool::{Job, Pool};
use fastedit_core::watchplan;
use std::io;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

const LINGER: Duration = Duration::from_secs(2);
/// Of each pool's 32 threads, those network shares never take.
const LOCAL: usize = 8;

#[cfg(test)]
thread_local! {
    /// Stands in for a system that can start no thread.
    pub static FAIL: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn allowed() -> io::Result<()> {
    #[cfg(test)]
    if FAIL.get() {
        return Err(io::Error::other("測試用：無法建立執行緒"));
    }
    Ok(())
}
fn explain(e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("系統資源不足，無法啟動背景工作（{e}）。請關閉一些頁籤或其他程式後再試。"))
}

/// A thread of its own. If there is none, `f` is dropped here, on this thread.
pub fn spawn(f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    allowed().and_then(|_| std::thread::Builder::new().spawn(f).map(|_| ())).map_err(explain)
}

#[cfg(test)]
thread_local! {
    /// How many things this thread has handed over to be let go.
    pub static RELEASED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
/// Lets go of something that may take a while, such as the last handle of a file on a
/// share, away from the screen. Without a thread, it is dropped here and now.
pub fn release(t: impl Send + 'static) {
    #[cfg(test)]
    RELEASED.set(RELEASED.get() + 1);
    let _ = spawn(move || drop(t));
}

fn start(f: Job) -> io::Result<()> {
    std::thread::Builder::new().spawn(f).map(|_| ())
}
/// Reading the start of a file, which is what shows it.
fn openers() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::with_spawner(2, 32, LINGER, start).keeping_for_local(LOCAL))
}
/// Reading a whole file. Small ones, which cannot be edited until this is done, have a
/// line of their own and never wait behind gigabytes.
fn scanners() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::with_spawner(1, 32, LINGER, start).keeping_for_local(LOCAL))
}

pub fn open_job(path: &Path, tab: u64, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let group = watchplan::group(&path.to_string_lossy());
    allowed().and_then(|_| openers().submit(&group, tab, f)).map_err(explain)
}
pub fn scan_job(path: &Path, tab: u64, large: bool, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let mut group = watchplan::group(&path.to_string_lossy());
    if large {
        group.push_str("|large");
    }
    allowed().and_then(|_| scanners().submit(&group, tab, f)).map_err(explain)
}
/// Tries again for work no thread could be started for.
pub fn kick() {
    openers().kick();
    scanners().kick();
    fastedit_core::source::kick_readers();
}
/// The tab on screen does not wait behind the others.
pub fn first(tab: u64) {
    openers().promote(tab);
    scanners().promote(tab);
}
