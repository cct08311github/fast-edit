//! Every thread the program starts goes through here, so that a system that can give no
//! more of them leaves the program running and the documents in it. Opening and indexing
//! files wait in line, at most four at once for one drive or share.
use fastedit_core::pool::{Job, Pool};
use fastedit_core::{watchplan, Document, Source};
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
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

fn stale() -> &'static Arc<Releases> {
    static STALE: OnceLock<Arc<Releases>> = OnceLock::new();
    STALE.get_or_init(|| Arc::new(Releases::new(Pool::with_spawner(2, 2, LINGER, start), 256)))
}

/// Values the UI already owns have no sender to return them to. This
/// best-effort path can still release synchronously under resource pressure.
pub fn release(t: impl Send + 'static) {
    stale().submit(t);
}

/// Called by producers, before posting to the UI. A stale reply might
/// own the last handle of a share. Reserve space for its disposal first.
pub fn offer<T: Send + 'static>(value: T, post: impl FnOnce(Reply<T>)) {
    stale().offer(value, post);
}

enum Return<T> {
    Reserved(Arc<Releases>, Slot),
    Sender(mpsc::Sender<T>),
}

pub struct Reply<T: Send + 'static>(Option<(T, Return<T>)>);

impl<T: Send + 'static> Reply<T> {
    pub fn take(mut self) -> T {
        // Release the reservation or signal the sender before invoking
        // a callback that might start more work.
        self.0.take().unwrap().0
    }
}

impl<T: Send + 'static> Drop for Reply<T> {
    fn drop(&mut self) {
        if let Some((value, route)) = self.0.take() {
            match route {
                Return::Reserved(q, slot) => q.schedule(Box::new(move || {
                    drop(value);
                    drop(slot);
                })),
                Return::Sender(tx) => { let _ = tx.send(value); }
            }
        }
    }
}

struct Releases {
    pool: Pool,
    pending: Arc<AtomicUsize>,
    limit: usize,
    retry: Mutex<Vec<Job>>,
}

struct Slot(Arc<AtomicUsize>);
impl Slot {
    fn reserve(count: &Arc<AtomicUsize>, limit: usize) -> Option<Self> {
        count.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| (n < limit).then(|| n + 1)).ok()?;
        Some(Self(count.clone()))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

impl Releases {
    fn new(pool: Pool, limit: usize) -> Self {
        Self { pool, pending: Arc::default(), limit, retry: Mutex::default() }
    }

    fn reserve(&self) -> Option<Slot> {
        Slot::reserve(&self.pending, self.limit)
    }

    fn offer<T: Send + 'static>(self: &Arc<Self>, value: T, post: impl FnOnce(Reply<T>)) {
        if let Some(slot) = self.reserve() {
            post(Reply(Some((value, Return::Reserved(self.clone(), slot)))));
        } else {
            // Backpressure only on the producer. The window can still take
            // a current result immediately, even if both workers are stuck.
            let (tx, rx) = mpsc::channel();
            post(Reply(Some((value, Return::Sender(tx)))));
            drop(rx.recv());
        }
    }

    fn schedule(&self, job: Job) {
        if let Err(job) = self.try_schedule(job) {
            self.retry.lock().unwrap_or_else(|e| e.into_inner()).push(job);
        }
    }

    fn try_schedule(&self, job: Job) -> Result<(), Job> {
        // Pool::submit drops a rejected closure. Keep the job and its
        // slot until a worker actually takes it. Never close under a lock.
        let held = Arc::new(Mutex::new(Some(job)));
        let next = held.clone();
        let result = allowed().and_then(|_| self.pool.submit("", 0, move || {
            let job = next.lock().unwrap().take().unwrap();
            job();
        }));
        result.map_err(|_| held.lock().unwrap().take().unwrap())
    }

    fn kick(&self) {
        self.pool.kick();
        let mut jobs = std::mem::take(&mut *self.retry.lock().unwrap_or_else(|e| e.into_inner())).into_iter();
        while let Some(job) = jobs.next() {
            if let Err(job) = self.try_schedule(job) {
                // A timer tick should not try to start hundreds of threads
                // while the system cannot provide even one.
                let mut retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
                retry.push(job);
                retry.extend(jobs);
                break;
            }
        }
    }

    fn submit(&self, value: impl Send + 'static) {
        // Count running drops too. An exhausted queue or a rejected job
        // releases the value here without starting an extra thread.
        if allowed().is_err() { return }
        let Some(slot) = self.reserve() else { return };
        let _ = self.pool.submit("", 0, move || {
            drop(value);
            drop(slot);
        });
    }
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
struct FileReleases {
    pool: Pool,
    local: Arc<AtomicUsize>,
    remote: Arc<AtomicUsize>,
    limit: usize,
}

impl FileReleases {
    fn new(pool: Pool, limit: usize) -> Self {
        Self { pool, local: Arc::default(), remote: Arc::default(), limit }
    }

    fn submit(&self, group: &str, value: impl Send + 'static) {
        // Bound both queued and running work. If either threads or space
        // run out, the caller releases its own value exactly once.
        if allowed().is_err() { return }
        let counter = if watchplan::is_share(group) { &self.remote } else { &self.local };
        let Some(slot) = Slot::reserve(counter, self.limit) else { return };
        let _ = self.pool.submit(group, 0, move || {
            drop(value);
            drop(slot);
        });
    }
}

fn releasers() -> &'static FileReleases {
    static QUEUE: OnceLock<FileReleases> = OnceLock::new();
    QUEUE.get_or_init(|| FileReleases::new(Pool::with_spawner(2, 16, LINGER, start).keeping_for_local(4), 256))
}

pub fn release_file(path: Option<&Path>, value: impl Send + 'static) {
    let group = path.map_or_else(String::new, |p| watchplan::group(&p.to_string_lossy()));
    releasers().submit(&group, value);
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
    releasers().pool.kick();
    stale().kick();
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
    fn a_stalled_share_cannot_fill_the_local_release_queue() {
        let q = FileReleases::new(Pool::new(2, 3, LINGER).keeping_for_local(1), 3);
        let group = r"\\synthetic\slow";
        let caller = current().id();
        let resume: [_; 2] = std::array::from_fn(|_| {
            let (started, ready) = channel();
            let (release, resume) = channel();
            q.submit(group, Hold { caller, started, resume });
            assert_ne!(ready.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
            release
        });
        let (tx, rx) = channel();
        q.submit(group, Ticket(0, tx.clone()));
        for n in 1..1000 {
            q.submit(group, Ticket(n, tx.clone()));
            assert_eq!(rx.try_recv().unwrap(), (n, caller));
        }
        assert_eq!(q.remote.load(Ordering::Relaxed), 3);
        q.submit("C:", Ticket(1000, tx));
        let (n, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 1000);
        assert_ne!(worker, caller);
        drop(resume);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().0, 0);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn taking_a_reserved_reply_releases_capacity_before_its_callback() {
        let q = Arc::new(Releases::new(Pool::new(1, 1, LINGER), 1));
        let (tx, rx) = channel();
        q.offer(Ticket(0, tx.clone()), |reply| {
            assert_eq!(q.pending.load(Ordering::Relaxed), 1);
            let ticket = reply.take();
            assert_eq!(q.pending.load(Ordering::Relaxed), 0);
            drop(ticket);
        });
        assert_eq!(rx.try_recv().unwrap(), (0, current().id()));
        let _last = q.reserve().unwrap();
        let producer = std::thread::spawn(move || q.offer(Ticket(1, tx), drop));
        let sender = producer.thread().id();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (1, sender));
        producer.join().unwrap();
    }

    #[test]
    fn a_tick_stops_after_the_first_failed_release_and_retains_all_jobs() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn transient(f: Job) -> io::Result<()> {
            if CALLS.fetch_add(1, Ordering::Relaxed) < 2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(f)
        }
        let q = Arc::new(Releases::new(Pool::with_spawner(1, 1, LINGER, transient), 8));
        let (tx, rx) = channel();
        crate::resources::starved(|| {
            for n in 0..8 {
                q.offer(Ticket(n, tx.clone()), drop);
            }
        });
        drop(tx);
        for count in [1, 2] {
            q.kick();
            assert_eq!(CALLS.load(Ordering::Relaxed), count);
            assert_eq!(q.pending.load(Ordering::Relaxed), 8);
            assert!(rx.try_recv().is_err());
        }
        q.kick();
        for n in 0..8 {
            let (got, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(n, got);
            assert_ne!(worker, current().id());
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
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

    // Hold both slots of a group until the returned senders are dropped.
    // Earlier work in that group must have finished once both slots are held.
    fn occupy(path: Option<&Path>) -> [Sender<()>; 2] {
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

    #[test]
    fn a_rejected_stale_result_releases_its_slot_and_drops_once_here() {
        let q = Releases::new(Pool::with_spawner(1, 1, LINGER, |_| Err(io::ErrorKind::WouldBlock.into())), 1);
        let (tx, rx) = channel();
        for n in 0..3 {
            q.submit(Ticket(n, tx.clone()));
            assert_eq!(rx.try_recv().unwrap(), (n, current().id()));
            assert_eq!(q.pending.load(Ordering::Relaxed), 0);
        }
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn exhausted_reply_capacity_returns_the_stale_value_to_its_sender() {
        let q = Arc::new(Releases::new(Pool::new(1, 1, LINGER), 1));
        let (tx, rx) = channel();
        let (send, receive) = channel();
        let (resume, hold) = channel();
        struct Blocked(Receiver<()>, Sender<ThreadId>, ThreadId);
        impl Drop for Blocked {
            fn drop(&mut self) {
                let here = current().id();
                let _ = self.1.send(here);
                if here != self.2 {
                    let _ = self.0.recv();
                }
            }
        }
        let caller = current().id();
        q.offer(Blocked(hold, tx, caller), drop);
        assert_ne!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
        let (gone, done) = channel();
        let producer = q.clone();
        let sender = std::thread::spawn(move || {
            producer.offer(Ticket(1, gone.clone()), |r| send.send(r).unwrap());
            producer.offer(Ticket(2, gone), |r| send.send(r).unwrap());
        });
        let thread = sender.thread().id();
        drop(receive.recv_timeout(Duration::from_secs(10)).unwrap());
        assert_eq!(done.recv_timeout(Duration::from_secs(10)).unwrap(), (1, thread));
        let live = receive.recv_timeout(Duration::from_secs(10)).unwrap().take();
        sender.join().unwrap();
        assert_eq!(q.pending.load(Ordering::Relaxed), 1);
        assert_eq!(q.pool.threads(), 1);
        drop(resume);
        drop(live);
        assert_eq!(done.try_recv().unwrap(), (2, caller));
        assert!(done.try_recv().is_err());
    }

    #[test]
    fn a_rejected_release_waits_for_the_timer_without_losing_the_reply() {
        use std::sync::atomic::AtomicBool;
        static REFUSE: AtomicBool = AtomicBool::new(true);
        fn transient(f: Job) -> io::Result<()> {
            if REFUSE.swap(false, Ordering::Relaxed) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(f)
        }
        let q = Arc::new(Releases::new(Pool::with_spawner(1, 1, LINGER, transient), 2));
        let (tx, rx) = channel();
        q.offer(Ticket(1, tx.clone()), drop);
        crate::resources::starved(|| q.offer(Ticket(2, tx), drop));
        assert_eq!(q.pending.load(Ordering::Relaxed), 2);
        assert!(rx.try_recv().is_err());
        q.kick();
        q.kick();
        for n in [1, 2] {
            let (got, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(n, got);
            assert_ne!(worker, current().id());
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
        let (tx, rx) = channel();
        q.pool.submit("", 0, move || tx.send(()).unwrap()).unwrap();
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(q.pending.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_second_releaser_can_be_started_after_a_transient_failure() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn transient(f: Job) -> io::Result<()> {
            if CALLS.fetch_add(1, Ordering::Relaxed) == 1 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(f)
        }
        let q = Arc::new(Releases::new(Pool::with_spawner(2, 2, LINGER, transient), 2));
        let (seen, waiting) = channel();
        let (resume, hold) = channel::<()>();
        q.pool.submit("", 0, move || {
            seen.send(current().id()).unwrap();
            let _ = hold.recv();
        }).unwrap();
        let blocked = waiting.recv_timeout(Duration::from_secs(10)).unwrap();
        let (tx, rx) = channel();
        q.offer(Ticket(8, tx), drop);
        assert_eq!(CALLS.load(Ordering::Relaxed), 2);
        assert!(rx.try_recv().is_err());
        q.kick();
        let (n, released) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 8);
        assert_ne!(blocked, released);
        assert_ne!(released, current().id());
        drop(resume);
    }

    #[test]
    fn stale_results_have_bounded_backlog_even_when_a_drop_blocks() {
        struct Blocked(Sender<ThreadId>, Receiver<()>, ThreadId);
        impl Drop for Blocked {
            fn drop(&mut self) {
                let id = current().id();
                if self.0.send(id).is_ok() && id != self.2 {
                    let _ = self.1.recv();
                }
            }
        }

        let q = Releases::new(Pool::new(1, 1, LINGER), 2);
        let (started, ready) = channel();
        let (resume, hold) = channel();
        let (tx, rx) = channel();
        let caller = current().id();
        q.submit(Blocked(started, hold, caller));
        let worker = ready.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(worker, caller);
        q.submit(Ticket(1, tx.clone()));
        q.submit(Ticket(2, tx));
        assert_eq!(q.pending.load(Ordering::Relaxed), 2);
        assert_eq!(rx.try_recv().unwrap(), (2, caller));
        assert_eq!(q.pool.threads(), 1);
        drop(resume);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (1, worker));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
        // No release is still in flight after the next job on this worker.
        let (done, end) = channel();
        q.pool.submit("", 0, move || done.send(()).unwrap()).unwrap();
        end.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(q.pending.load(Ordering::Relaxed), 0);
    }
}
