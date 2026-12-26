//! Every thread the program starts goes through here, so that a system that can give no
//! more of them leaves the program running and the documents in it. Opening and indexing
//! files wait in line, at most four at once for one drive or share.
use fastedit_core::pool::{Job, Pool};
use fastedit_core::{watchplan, Document, Source};
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};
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

/// Lets go of something that may take a while, such as the last handle of a file on a
/// share, away from the screen. Without a thread, it is dropped here and now.
pub fn release(t: impl Send + 'static) {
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

/// Keep drops off both the screen and the opening/indexing workers. Two
/// per volume or share, with local capacity even when remote closes stall.
fn releasers() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::with_spawner(2, 16, LINGER, start).keeping_for_local(4))
}

pub fn release_file(path: Option<&Path>, value: impl Send + 'static) {
    let group = path.map_or_else(String::new, |p| watchplan::group(&p.to_string_lossy()));
    // A submission failure drops the closure (and its capture) here.
    let _ = allowed().and_then(|_| releasers().submit(&group, 0, move || drop(value)));
}

/// The reader closes a file when loading all its bytes. Such buffers need
/// not wait behind slow closes on the same share. Undo or redo can still
/// retain other sources, even when the current document is clean.
pub fn release_document(path: Option<&Path>, old: (Document, Arc<Source>)) {
    let resident = !old.0.has_history() && old.1.in_memory() && old.0.snapshot().base().is_none_or(|base| base.in_memory());
    release_file(if resident { None } else { path }, old);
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
    releasers().kick();
    fastedit_core::source::kick_readers();
}
/// The tab on screen does not wait behind the others.
pub fn first(tab: u64) {
    openers().promote(tab);
    scanners().promote(tab);
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastedit_core::{EditKind, Enc, Snapshot};
    use std::sync::mpsc::{channel, Receiver, Sender};
    use std::thread::{current, ThreadId};

    struct Ticket(usize, Sender<(usize, ThreadId)>);
    impl Drop for Ticket {
        fn drop(&mut self) {
            self.1.send((self.0, current().id())).unwrap();
        }
    }

    #[test]
    fn releasing_a_batch_reuses_workers_and_never_drops_twice() {
        let (tx, rx) = channel();
        let path = Path::new(r"\\synthetic\release\batch");
        for n in 0..100 {
            release_file(Some(path), Ticket(n, tx.clone()));
        }
        drop(tx);
        let mut seen = vec![];
        let mut workers = std::collections::HashSet::new();
        while let Ok((n, thread)) = rx.recv_timeout(Duration::from_secs(10)) {
            assert_ne!(thread, current().id());
            seen.push(n);
            workers.insert(thread);
        }
        seen.sort_unstable();
        assert_eq!(seen, (0..100).collect::<Vec<_>>());
        assert!(workers.len() < 100);
    }

    // Hold both slots of a group until the returned senders are dropped.
    // Earlier work in that group must have finished once both slots are held.
    fn occupy(path: Option<&Path>) -> [Sender<()>; 2] {
        struct Hold {
            caller: ThreadId,
            started: Sender<ThreadId>,
            resume: Receiver<()>,
        }
        impl Drop for Hold {
            fn drop(&mut self) {
                let worker = current().id();
                // Never block the caller on a synchronous fallback.
                if self.started.send(worker).is_ok() && worker != self.caller {
                    let _ = self.resume.recv();
                }
            }
        }

        let caller = current().id();
        std::array::from_fn(|_| {
            let (started, ready) = channel();
            let (release, resume) = channel();
            release_file(path, Hold { caller, started, resume });
            assert_ne!(ready.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
            release
        })
    }

    #[test]
    fn resident_documents_do_not_wait_for_two_slow_closes_on_their_share() {
        // Only the queue sees this name. All bytes are synthetic and resident.
        let path = Some(Path::new(r"\\synthetic\slow-closes\file.txt"));
        let share = occupy(path);
        let local = occupy(None);
        let document = || {
            let source = Source::from_bytes(b"sample".to_vec(), Enc::Utf8);
            let doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
            (Arc::downgrade(&source), (doc, source))
        };
        let (resident, old) = document();
        release_document(path, old);
        let (history, (mut doc, source)) = document();
        doc.edit(0, 0, b"x", 0, EditKind::Single);
        assert_eq!(doc.undo(1), Some(0));
        assert!(doc.has_history() && !doc.dirty());
        release_document(path, (doc, source));

        assert!(resident.upgrade().is_some());
        drop(local);
        drop(occupy(None));
        assert!(resident.upgrade().is_none());
        assert!(history.upgrade().is_some());
        drop(share);
        drop(occupy(path));
        assert!(history.upgrade().is_none());
    }

    #[test]
    fn releases_synchronously_when_no_worker_can_be_started() {
        let (tx, rx) = channel();
        FAIL.set(true);
        release_file(None, Ticket(1, tx));
        FAIL.set(false);
        assert_eq!(rx.try_recv().unwrap(), (1, current().id()));
        assert!(rx.try_recv().is_err());
    }
}
