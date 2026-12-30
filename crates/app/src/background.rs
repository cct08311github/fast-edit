//! Every thread the program starts goes through here, so that a system that can give no
//! more of them leaves the program running and the documents in it. Opening and indexing
//! files wait in line, at most four at once for one drive or share.
use fastedit_core::pool::{Job, Pool};
use fastedit_core::{watchplan, Document, Snapshot, Source};
use std::collections::HashMap;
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

#[cfg(test)]
/// Runs `f` as on a system that can start no thread.
pub(crate) fn starved(f: impl FnOnce()) {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            FAIL.set(self.0);
        }
    }
    let _restore = Restore(FAIL.replace(true));
    f();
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

/// A reply can own both a snapshot and a separately reopened file. Keep
/// their share handles until the callback returns. A later check inside
/// the callback can still discard an accepted reply.
#[derive(Default)]
pub struct Sources([Option<Arc<Source>>; 2]);

impl Sources {
    pub fn one(source: Option<&Arc<Source>>) -> Self {
        Self::new([source, None])
    }

    pub fn snapshots(input: &Snapshot, output: Option<&Snapshot>) -> Self {
        Self::new([input.base(), output.and_then(Snapshot::base)])
    }

    fn new(sources: [Option<&Arc<Source>>; 2]) -> Self {
        Self(sources.map(|s| s.filter(|s| s.share_group().is_some()).cloned()))
    }

    fn remote(&self) -> bool {
        self.0.iter().any(Option::is_some)
    }

    fn group(&self) -> String {
        self.0.iter().flatten().find_map(|s| s.share_group()).unwrap_or_default().to_owned()
    }

    /// Only from a callback guarded by the same sources. If there is no
    /// space left, synchronous cleanup cannot close the last share handle.
    pub fn release(self, value: impl Send + 'static) {
        stale().lane(&self).submit_in(&self.group(), (value, self));
    }
}

struct ReplyQueues {
    local: Arc<Releases>,
    remote: Arc<Releases>,
}

impl ReplyQueues {
    fn new(limit: usize) -> Self {
        let queue = |workers| Arc::new(Releases::new(Pool::with_spawner(1, workers, LINGER, start), limit));
        Self { local: queue(1), remote: queue(8) }
    }

    fn lane(&self, sources: &Sources) -> &Arc<Releases> {
        if sources.remote() { &self.remote } else { &self.local }
    }

    fn offer<T: Send + 'static>(&self, sources: Sources, value: T, post: impl FnOnce(Reply<T>)) {
        self.lane(&sources).offer(sources, value, post);
    }

    fn kick(&self) {
        self.local.kick();
        self.remote.kick();
    }
}

fn stale() -> &'static ReplyQueues {
    static STALE: OnceLock<ReplyQueues> = OnceLock::new();
    // One local worker and up to eight shares, one worker per share.
    // Both lanes count reservations and retries toward their 128 slots.
    STALE.get_or_init(|| ReplyQueues::new(128))
}

/// For in-memory values only. No producer owns these after they reach the UI.
pub fn release(value: impl Send + 'static) {
    stale().local.submit(value);
}

/// Only a producer may post asynchronously. It must hold no lock needed by
/// the consumer. At capacity it waits for the window to handle or discard
/// the reply, so detach must drain the queue before joining any producers.
/// The synchronous test entry point consumes its reply inline.
pub fn offer<T: Send + 'static>(sources: Sources, value: T, post: impl FnOnce(Reply<T>)) {
    stale().offer(sources, value, post);
}

enum Return<T> {
    Reserved(Arc<Releases>, Slot),
    Sender(mpsc::SyncSender<(Option<T>, Sources)>),
}

pub struct Reply<T: Send + 'static> {
    value: Option<T>,
    sources: Sources,
    route: Option<Return<T>>,
}

impl<T: Send + 'static> Reply<T> {
    pub fn dispatch(mut self, run: impl FnOnce(T)) {
        let value = self.value.take().unwrap();
        if !self.sources.remote() {
            // No file needs protecting. Free the slot or wake the producer
            // before the callback starts any other work.
            self.route = None;
        }
        run(value);
    }
}

impl<T: Send + 'static> Drop for Reply<T> {
    fn drop(&mut self) {
        let Some(route) = self.route.take() else { return };
        let payload = (self.value.take(), std::mem::take(&mut self.sources));
        match route {
            Return::Reserved(q, slot) => q.schedule(payload.1.group(), Box::new(move || {
                drop(payload);
                drop(slot);
            })),
            Return::Sender(tx) => { let _ = tx.send(payload); }
        }
    }
}

struct Releases {
    pool: Pool,
    pending: Arc<AtomicUsize>,
    limit: usize,
    retry: Mutex<Vec<(String, Job)>>,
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

    fn offer<T: Send + 'static>(self: &Arc<Self>, sources: Sources, value: T, post: impl FnOnce(Reply<T>)) {
        let reply = |route| Reply { value: Some(value), sources, route: Some(route) };
        if let Some(slot) = self.reserve() {
            post(reply(Return::Reserved(self.clone(), slot)));
        } else {
            // If post unwinds after enqueueing the message, the worker
            // still owns its end until the window has disposed of the reply.
            // Only Reply::drop sends, once. The window never waits for space.
            let (tx, rx) = mpsc::sync_channel(1);
            let sent = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| post(reply(Return::Sender(tx)))));
            drop(rx.recv());
            if let Err(panic) = sent {
                std::panic::resume_unwind(panic);
            }
        }
    }

    fn schedule(&self, group: String, job: Job) {
        if let Err(job) = self.try_schedule(&group, job) {
            self.retry.lock().unwrap_or_else(|e| e.into_inner()).push((group, job));
        }
    }

    fn try_schedule(&self, group: &str, job: Job) -> Result<(), Job> {
        // Pool::submit drops a rejected closure. Keep the job and its
        // slot until a worker actually takes it. Never close under a lock.
        let held = Arc::new(Mutex::new(Some(job)));
        let next = held.clone();
        let result = allowed().and_then(|_| self.pool.submit(group, 0, move || {
            let job = next.lock().unwrap().take().unwrap();
            job();
        }));
        result.map_err(|_| held.lock().unwrap().take().unwrap())
    }

    fn kick(&self) {
        self.pool.kick();
        let mut jobs = std::mem::take(&mut *self.retry.lock().unwrap_or_else(|e| e.into_inner())).into_iter();
        while let Some((group, job)) = jobs.next() {
            if let Err(job) = self.try_schedule(&group, job) {
                // A timer tick should not try to start hundreds of threads
                // while the system cannot provide even one.
                let mut retry = self.retry.lock().unwrap_or_else(|e| e.into_inner());
                retry.push((group, job));
                retry.extend(jobs);
                break;
            }
        }
    }

    fn submit(&self, value: impl Send + 'static) {
        self.submit_in("", value);
    }

    fn submit_in(&self, group: &str, value: impl Send + 'static) {
        // Count running drops too. An exhausted queue or a rejected job
        // releases the value here without starting an extra thread.
        if allowed().is_err() { return }
        let Some(slot) = self.reserve() else { return };
        let _ = self.pool.submit(group, 0, move || {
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
    // Once the window accepts a file there is no producer to hand it
    // back to. Keep one reference per share source until it can close.
    shares: Arc<Mutex<HashMap<u64, Arc<Source>>>>,
    max_sources: usize,
}

impl FileReleases {
    // Each tab can own a file and a distinct snapshot base. A replacement
    // must acquire its own reservation before the old pair can be released.
    fn source_limit(tabs: usize) -> usize {
        tabs * 2 + 1
    }

    fn new(pool: Pool, limit: usize) -> Self {
        Self {
            pool, local: Arc::default(), remote: Arc::default(), limit,
            shares: Arc::default(), max_sources: Self::source_limit(fastedit_core::session::MAX_TABS),
        }
    }

    fn accept<T>(&self, value: io::Result<T>, source: impl FnOnce(&T) -> Option<&Arc<Source>>) -> io::Result<T> {
        let value = value?;
        if let Some(source) = source(&value) {
            self.admit(source)?;
        }
        Ok(value)
    }

    /// Reserve before replacing a document. A stalled share must not
    /// invalidate the previous tab or fill an unbounded list of old files.
    fn admit(&self, source: &Arc<Source>) -> io::Result<()> {
        if source.share_group().is_none() { return Ok(()) }
        let mut shares = self.shares.lock().unwrap();
        if shares.contains_key(&source.id()) { return Ok(()) }
        if shares.len() >= self.max_sources {
            let waiting = self.remote.load(Ordering::Relaxed) != 0
                || shares.values().any(|s| s.in_memory() || Arc::strong_count(s) == 1);
            let message = if waiting {
                "仍有共用檔案等待關閉，請稍後再試。"
            } else {
                "使用中的共用檔案過多，請先關閉部分頁籤。"
            };
            return Err(io::Error::new(io::ErrorKind::WouldBlock, message));
        }
        shares.insert(source.id(), source.clone());
        Ok(())
    }

    fn kick(&self) {
        self.pool.kick();
        let mut ready = Vec::new();
        let mut resident = Vec::new();
        self.shares.lock().unwrap().retain(|_, source| {
            if source.in_memory() {
                // The reader now owns the close. Drop our reference outside the lock.
                resident.push(source.clone());
                return false;
            }
            // A running or queued close owns another reference. It cannot
            // be scheduled twice, even if the timer fires again.
            if Arc::strong_count(source) == 1 {
                if let Some(slot) = Slot::reserve(&self.remote, self.limit) {
                    ready.push((slot, source.clone()));
                }
            }
            true
        });
        if !resident.is_empty() {
            self.submit("", resident);
        }
        for (slot, source) in ready {
            let group = source.share_group().unwrap_or_default().to_owned();
            let shares = self.shares.clone();
            let queued = allowed().and_then(|_| self.pool.submit(&group, 0, move || {
                let held = shares.lock().unwrap().remove(&source.id());
                drop(held);
                drop(source);
                drop(slot);
            }));
            // On refusal every unsubmitted reference still has its owner
            // in the table. The next tick can retry; no new backlog.
            if queued.is_err() { break }
        }
    }

    fn group(share: Option<&str>, resident: bool, path: Option<&Path>) -> String {
        match share {
            Some(group) => group.to_owned(),
            None if resident => String::new(),
            None => path.map_or_else(String::new, |p| watchplan::group(&p.to_string_lossy())),
        }
    }

    fn file(&self, path: Option<&Path>, source: Arc<Source>) {
        let group = Self::group(source.share_group(), source.in_memory(), path);
        self.submit(&group, source);
    }

    fn document(&self, path: Option<&Path>, old: (Document, Arc<Source>)) {
        let base = old.0.snapshot().base();
        let share = old.1.share_group().or_else(|| base.and_then(|s| s.share_group()));
        // A resident source no longer owns its handle. Undo and redo can
        // retain other sources, in which case keep the original path hint.
        let resident = !old.0.has_history() && old.1.in_memory() && base.is_none_or(|s| s.in_memory());
        let group = Self::group(share, resident, path);
        self.submit(&group, old);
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

/// Called inside a guarded reply. Failure uses the original operation's
/// error path, before any incoming file can replace the current bytes.
pub fn accept_file<T>(value: io::Result<T>, source: impl FnOnce(&T) -> Option<&Arc<Source>>) -> io::Result<T> {
    releasers().accept(value, source)
}

pub fn release_file(path: Option<&Path>, source: Arc<Source>) {
    releasers().file(path, source);
}

pub fn release_document(path: Option<&Path>, old: (Document, Arc<Source>)) {
    releasers().document(path, old);
}

pub fn open_job(path: &Path, tab: u64, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let group = watchplan::group(&path.to_string_lossy());
    allowed().and_then(|_| openers().submit(&group, tab, f)).map_err(explain)
}
fn scan_group(path: &Path, large: bool) -> String {
    let mut group = watchplan::group(&path.to_string_lossy());
    if large {
        group.push_str("|large");
    }
    group
}
pub fn scan_job(path: &Path, tab: u64, large: bool, f: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let group = scan_group(path, large);
    allowed().and_then(|_| scanners().submit(&group, tab, f)).map_err(explain)
}
/// Tries again for work no thread could be started for.
pub fn kick() {
    openers().kick();
    scanners().kick();
    releasers().kick();
    stale().kick();
    fastedit_core::source::kick_readers();
}
/// The tab on screen does not wait behind the others.
pub fn first(tab: u64) {
    first_in(tab, [openers(), scanners()]);
}

fn first_in(tab: u64, pools: [&Pool; 2]) {
    for pool in pools {
        pool.promote(tab);
    }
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

    fn paged(path: &str, ticket: impl Send + Sync + 'static) -> Arc<Source> {
        // Only the scheduler sees this name. The handle is a local read-only
        // fixture, never a connection to the synthetic share.
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        Source::from_pinned(Path::new(path), file, 1, Arc::new(move || { let _ = &ticket; }))
    }

    #[test]
    fn accepting_then_discarding_a_share_at_capacity_leaves_the_last_handle_on_its_sender() {
        let q = Arc::new(Releases::new(Pool::new(1, 1, LINGER), 1));
        let _full = q.reserve().unwrap();
        let (gone, done) = channel();
        let (post, receive) = channel();
        let sender = std::thread::spawn(move || {
            let source = paged(r"\\synthetic\old\name", Ticket(7, gone));
            q.offer(Sources::one(Some(&source)), source, |reply| post.send(reply).unwrap());
        });
        let worker = sender.thread().id();
        let reply = receive.recv_timeout(Duration::from_secs(10)).unwrap();
        reply.dispatch(|source| {
            drop(source);
            assert!(done.try_recv().is_err());
        });
        sender.join().unwrap();
        assert_eq!(done.recv_timeout(Duration::from_secs(10)).unwrap(), (7, worker));
        assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn blocked_share_replies_cannot_exhaust_or_delay_local_replies() {
        let queues = ReplyQueues::new(2);
        let (tx, rx) = channel();
        let src = paged(r"\\synthetic\stalled\file", Ticket(9, tx.clone()));
        let caller = current().id();
        let (started, ready) = channel();
        let (release, resume) = channel();
        queues.offer(Sources::one(Some(&src)), Hold { caller, started, resume }, drop);
        let remote = ready.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(remote, caller);
        queues.offer(Sources::one(Some(&src)), Ticket(1, tx.clone()), drop);
        drop(src);
        assert_eq!(queues.remote.pending.load(Ordering::Relaxed), 2);
        // The local producer must return even before the window consumes its reply.
        let local = paged(r"C:\local", Ticket(3, tx.clone()));
        std::thread::scope(|scope| {
            let queues = &queues;
            let (post, receive) = channel();
            let (done, returned) = channel();
            scope.spawn(move || {
                queues.offer(Sources::one(Some(&local)), local, |reply| post.send(reply).unwrap());
                done.send(()).unwrap();
            });
            returned.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(queues.local.pending.load(Ordering::Relaxed), 1);
            drop(receive.try_recv().unwrap());
        });
        let (n, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 3);
        assert_ne!(worker, remote);
        assert_ne!(worker, caller);
        drop(tx);
        drop(release);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (1, remote));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (9, remote));
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_stalled_reply_cannot_retain_another_shares_accepted_file_even_after_retry() {
        struct Closed(usize, Sender<(usize, ThreadId)>);
        impl Drop for Closed {
            fn drop(&mut self) {
                // An earlier timeout must not cause a second panic during cleanup.
                let _ = self.1.send((self.0, current().id()));
            }
        }
        for retry in [false, true] {
            let queues = ReplyQueues::new(4);
            let files = FileReleases::new(Pool::new(1, 2, LINGER), 2);
            let caller = current().id();
            let timeout = Duration::from_secs(10);
            let (started, ready) = channel();
            let (release, resume) = channel();
            let slow = paged(r"\\synthetic\slow\file", ());
            queues.offer(Sources::one(Some(&slow)), Hold { caller, started, resume }, drop);
            let blocked = ready.recv_timeout(timeout).unwrap();
            assert_ne!(blocked, caller);
            let (tx, rx) = channel();
            let fast = paged(r"\\synthetic\fast\file", Closed(2, tx.clone()));
            let group = fast.share_group().unwrap().to_owned();
            assert_ne!(slow.share_group(), Some(group.as_str()));
            let dispatch = || {
                queues.offer(Sources::one(Some(&slow)), Closed(1, tx), drop);
                queues.offer(Sources::one(Some(&fast)), fast, |reply| {
                    reply.dispatch(|source| files.admit(&source).unwrap());
                });
            };
            if retry {
                starved(dispatch);
                assert_eq!(queues.remote.retry.lock().unwrap().len(), 2);
                queues.kick();
            } else {
                dispatch();
            }
            // Wait for all preceding drops on the second share, not the first.
            let (done, barrier) = channel();
            queues.remote.pool.submit(&group, 0, move || { let _ = done.send(()); }).unwrap();
            let closed = barrier.recv_timeout(timeout).and_then(|_| {
                files.kick();
                rx.recv_timeout(timeout)
            });
            drop(release);
            let (n, worker) = closed.unwrap();
            assert_eq!(n, 2);
            assert_ne!(worker, caller);
            assert_eq!(rx.recv_timeout(timeout).unwrap(), (1, blocked));
            assert!(files.shares.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn both_snapshot_bases_remain_guarded_even_when_the_callback_drops_them() {
        let queues = ReplyQueues::new(1);
        let (tx, rx) = channel();
        let snapshot = |path, n| Snapshot::from_source(paged(path, Ticket(n, tx.clone())), Enc::Utf8);
        let input = snapshot(r"\\synthetic\before\old", 1);
        let output = snapshot(r"\\synthetic\after\new", 2);
        let memory = Snapshot::from_source(Source::from_bytes(Vec::new(), Enc::Utf8), Enc::Utf8);
        assert!(Sources::snapshots(&memory, Some(&output)).remote());
        assert!(Sources::snapshots(&input, Some(&memory)).remote());
        assert!(!Sources::snapshots(&memory, None).remote());
        let sources = Sources::snapshots(&input, Some(&output));
        drop(tx);
        starved(|| {
            queues.offer(sources, (input, output), |reply| {
                reply.dispatch(|pair| {
                    drop(pair);
                    assert!(rx.try_recv().is_err());
                });
            });
        });
        assert_eq!(queues.remote.pending.load(Ordering::Relaxed), 1);
        assert!(rx.try_recv().is_err());
        queues.kick();
        for n in 1..=2 {
            let (ticket, id) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(ticket, n);
            assert_ne!(id, current().id());
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
    }

    #[test]
    fn a_panicking_post_still_takes_back_a_queued_reply_at_capacity() {
        let q = Arc::new(Releases::new(Pool::new(1, 1, LINGER), 1));
        let _full = q.reserve().unwrap();
        let (gone, done) = channel();
        let (send, receive) = channel();
        let sender = std::thread::spawn(move || {
            q.offer(Sources::default(), Ticket(1, gone), |reply| {
                send.send(reply).unwrap();
                panic!("failed after posting");
            });
        });
        let worker = sender.thread().id();
        drop(receive.recv_timeout(Duration::from_secs(10)).unwrap());
        assert!(sender.join().is_err());
        assert_eq!(done.recv_timeout(Duration::from_secs(10)).unwrap(), (1, worker));
        assert_eq!(done.try_recv(), Err(mpsc::TryRecvError::Disconnected));
    }

    #[test]
    fn disposing_a_reply_does_not_hold_the_retry_or_job_lock() {
        struct Reenter(Arc<Releases>, Sender<()>);
        impl Drop for Reenter {
            fn drop(&mut self) {
                assert!(self.0.retry.try_lock().is_ok());
                self.0.kick();
                self.1.send(()).unwrap();
            }
        }
        let q = Arc::new(Releases::new(Pool::new(1, 1, LINGER), 1));
        let (tx, rx) = channel();
        starved(|| q.offer(Sources::default(), Reenter(q.clone(), tx), drop));
        q.kick();
        rx.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn failed_open_scan_and_spawn_report_the_original_failure_without_running() {
        let path = Path::new(r"\\synthetic\slow\open");
        let rejected = || panic!("a rejected job was run");
        let previous = FAIL.get();
        starved(|| {
            let underlying = allowed().unwrap_err();
            for result in [spawn(rejected), open_job(path, 8, rejected), scan_job(path, 8, true, rejected)] {
                let err = result.unwrap_err();
                assert_eq!(err.kind(), underlying.kind());
                assert!(err.to_string().contains(&underlying.to_string()));
                assert!(err.to_string().contains("無法啟動背景工作"));
            }
        });
        assert_eq!(FAIL.get(), previous);
    }

    #[test]
    fn a_large_share_scan_preserves_local_capacity_and_prioritises_the_front_tab() {
        let path = Path::new(r"\\?\UNC\synthetic\slow\file");
        let large = scan_group(path, true);
        let small = scan_group(path, false);
        assert_eq!(large, format!("{small}|large"));
        assert!(watchplan::is_share(&large));
        assert!(!watchplan::is_share(&scan_group(Path::new(r"C:\data\file"), true)));
        let pool = Pool::new(1, 2, LINGER).keeping_for_local(1);
        let (start, started) = channel();
        let (release, resume) = channel::<()>();
        pool.submit(&large, 1, move || {
            start.send(()).unwrap();
            let _ = resume.recv();
        }).unwrap();
        started.recv_timeout(Duration::from_secs(10)).unwrap();
        let (tx, rx) = channel();
        for id in 2..=3 {
            let send = tx.clone();
            pool.submit(&small, id, move || send.send(id).unwrap()).unwrap();
        }
        let opening = Pool::new(1, 1, LINGER);
        first_in(3, [&opening, &pool]);
        pool.submit("C:", 4, move || tx.send(4).unwrap()).unwrap();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), 4);
        drop(release);
        for n in [3, 2] {
            assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), n);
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
        q.offer(Sources::default(), Ticket(0, tx.clone()), |reply| {
            assert_eq!(q.pending.load(Ordering::Relaxed), 1);
            reply.dispatch(|ticket| {
                assert_eq!(q.pending.load(Ordering::Relaxed), 0);
                drop(ticket);
            });
        });
        assert_eq!(rx.try_recv().unwrap(), (0, current().id()));
        let _last = q.reserve().unwrap();
        let producer = std::thread::spawn(move || q.offer(Sources::default(), Ticket(1, tx), drop));
        let sender = producer.thread().id();
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), (1, sender));
        producer.join().unwrap();
    }

    #[test]
    fn a_tick_stops_after_the_first_failed_release_and_retains_all_jobs() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        CALLS.store(0, Ordering::Relaxed);
        fn transient(f: Job) -> io::Result<()> {
            if CALLS.fetch_add(1, Ordering::Relaxed) < 2 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(f)
        }
        let q = Arc::new(Releases::new(Pool::with_spawner(1, 1, LINGER, transient), 8));
        let (tx, rx) = channel();
        starved(|| {
            for n in 0..8 {
                q.offer(Sources::default(), Ticket(n, tx.clone()), drop);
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
        let q = FileReleases::new(Pool::new(2, 2, LINGER), 100);
        for n in 0..100 {
            q.submit(r"\\synthetic\release", Ticket(n, tx.clone()));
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
    fn occupy(q: &FileReleases, group: &str) -> [Sender<()>; 2] {
        let caller = current().id();
        std::array::from_fn(|_| {
            let (started, ready) = channel();
            let (release, resume) = channel();
            q.submit(group, Hold { caller, started, resume });
            assert_ne!(ready.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
            release
        })
    }

    #[test]
    fn resident_documents_do_not_wait_for_two_slow_closes_on_their_share() {
        // Only the queue sees this name. All bytes are synthetic and resident.
        let path = Path::new(r"\\synthetic\slow-closes\file.txt");
        let q = FileReleases::new(Pool::new(2, 4, LINGER).keeping_for_local(2), 10);
        let group = watchplan::group(&path.to_string_lossy());
        let share = occupy(&q, &group);
        let local = occupy(&q, "");
        let document = || {
            let source = Source::from_bytes(b"sample".to_vec(), Enc::Utf8);
            let doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
            (Arc::downgrade(&source), (doc, source))
        };
        let (resident, old) = document();
        q.document(Some(path), old);
        let file = Source::from_bytes(b"sample".to_vec(), Enc::Utf8);
        let standalone = Arc::downgrade(&file);
        q.file(Some(path), file);
        let (history, (mut doc, source)) = document();
        doc.edit(0, 0, b"x", 0, EditKind::Single);
        assert_eq!(doc.undo(1), Some(0));
        assert!(doc.has_history() && !doc.dirty());
        q.document(Some(path), (doc, source));

        assert!(resident.upgrade().is_some());
        assert!(standalone.upgrade().is_some());
        drop(local);
        drop(occupy(&q, ""));
        assert!(resident.upgrade().is_none());
        assert!(standalone.upgrade().is_none());
        assert!(history.upgrade().is_some());
        drop(share);
        drop(occupy(&q, &group));
        assert!(history.upgrade().is_none());
    }

    #[test]
    fn a_nonresident_source_or_base_keeps_its_share_after_a_path_change() {
        let q = FileReleases::new(Pool::new(2, 4, LINGER).keeping_for_local(2), 8);
        let path = r"\\synthetic\original\file";
        let share = occupy(&q, &watchplan::group(path));
        let (tx, rx) = channel();
        let resident = Source::from_bytes(vec![0], Enc::Utf8);
        for (source, base) in [(paged(path, Ticket(0, tx.clone())), resident.clone()), (resident, paged(path, Ticket(1, tx.clone())))] {
            let doc = Document::new(Snapshot::from_source(base, Enc::Utf8));
            assert!(!doc.has_history());
            q.document(Some(Path::new(r"C:\moved")), (doc, source));
        }
        drop(tx);
        drop(occupy(&q, "c:"));
        assert_eq!(q.remote.load(Ordering::Relaxed), 4);
        assert!(rx.try_recv().is_err());
        drop(share);
        let mut seen = vec![];
        while let Ok((n, worker)) = rx.recv_timeout(Duration::from_secs(10)) {
            assert_ne!(worker, current().id());
            seen.push(n);
        }
        seen.sort_unstable();
        assert_eq!(seen, [0, 1]);
    }

    #[test]
    fn every_tab_can_hold_distinct_file_and_base_while_a_replacement_is_admitted() {
        let mut q = FileReleases::new(Pool::new(1, 2, LINGER), 2);
        assert_eq!(q.max_sources, 2 * fastedit_core::session::MAX_TABS + 1);
        q.max_sources = FileReleases::source_limit(2);
        let tabs = [0, 1].map(|_| {
            let source = paged(r"\\synthetic\busy\file", ());
            let base = paged(r"\\synthetic\busy\base", ());
            q.admit(&source).unwrap();
            q.admit(&base).unwrap();
            let mut doc = Document::new(Snapshot::from_source(base, Enc::Utf8));
            doc.edit(0, 0, b"x", 0, EditKind::Single);
            assert!(doc.has_history());
            (doc, source)
        });
        let incoming = paged(r"\\synthetic\busy\reload", ());
        q.admit(&incoming).unwrap();
        assert_eq!(q.shares.lock().unwrap().len(), 5);
        drop(tabs);
    }

    #[test]
    fn busy_sources_explain_when_closing_a_tab_is_required() {
        let mut q = FileReleases::new(Pool::new(1, 2, LINGER), 2);
        q.max_sources = 2;
        let source = paged(r"\\synthetic\busy\file", ());
        let base = paged(r"\\synthetic\busy\base", ());
        let incoming = paged(r"\\synthetic\busy\reload", ());
        q.admit(&source).unwrap();
        q.admit(&base).unwrap();
        let error = q.admit(&incoming).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        assert!(error.to_string().contains("關閉部分頁籤"));
        drop(base);
        assert!(q.admit(&incoming).unwrap_err().to_string().contains("稍後再試"));
    }

    #[test]
    fn accepting_a_share_reserves_its_close_before_the_window_can_replace_a_document() {
        let mut q = FileReleases::new(Pool::new(1, 2, LINGER).keeping_for_local(1), 1);
        q.max_sources = 2;
        let caller = current().id();
        let (started, ready) = channel();
        let (release, resume) = channel();
        let group = r"\\synthetic\slow";
        q.submit(group, Hold { caller, started, resume });
        assert_ne!(ready.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
        let (tx, rx) = channel();
        let mut old = None;
        for n in 0..2 {
            let src = paged(group, Ticket(n, tx.clone()));
            q.admit(&src).unwrap();
            q.admit(&src).unwrap();
            let doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
            if let Some(previous) = old.replace((doc, src)) {
                q.document(None, previous);
            }
            q.kick();
            assert_eq!(q.remote.load(Ordering::Relaxed), 1);
            assert!(rx.try_recv().is_err());
        }
        let file = old.as_ref().unwrap().1.id();
        // The full queue must refuse the replacement before touching the old document.
        let replies = ReplyQueues::new(1);
        let (gone, done) = channel();
        let candidate = paged(group, Ticket(2, gone));
        replies.offer(Sources::one(Some(&candidate)), candidate, |reply| {
            reply.dispatch(|source| {
                let result = q.accept(Ok(source), |s| Some(s));
                let err = result.map(|new| {
                    let doc = Document::new(Snapshot::from_source(new.clone(), Enc::Utf8));
                    old = Some((doc, new));
                }).unwrap_err();
                assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
                assert!(err.to_string().contains("稍後再試"));
            });
        });
        let (n, worker) = done.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 2);
        assert_ne!(worker, caller);
        assert_eq!(old.as_ref().unwrap().1.id(), file);
        let resident = Source::from_bytes(vec![0], Enc::Utf8);
        q.admit(&resident).unwrap();
        let local = paged(r"C:\local", Ticket(3, tx.clone()));
        q.admit(&local).unwrap();
        q.submit("c:", local);
        let (n, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 3);
        assert_ne!(worker, caller);
        assert_eq!(q.shares.lock().unwrap().len(), 2);
        drop(release);
        let barrier = || {
            let (tx, rx) = channel();
            q.pool.submit(group, 0, move || tx.send(()).unwrap()).unwrap();
            rx.recv_timeout(Duration::from_secs(10)).unwrap();
        };
        barrier();
        q.kick();
        barrier();
        let (n, worker) = rx.try_recv().unwrap();
        assert_eq!(n, 0);
        assert_ne!(worker, caller);
        assert_eq!(q.shares.lock().unwrap().len(), 1);
        for n in 4..36 {
            let next = paged(group, Ticket(n, tx.clone()));
            q.admit(&next).unwrap();
            let doc = Document::new(Snapshot::from_source(next.clone(), Enc::Utf8));
            q.document(None, old.replace((doc, next)).unwrap());
            barrier();
            q.kick();
            barrier();
            let (ticket, worker) = rx.try_recv().unwrap();
            assert_eq!(ticket, if n == 4 { 1 } else { n - 1 });
            assert_ne!(worker, caller);
            assert_eq!(q.shares.lock().unwrap().len(), 1);
        }
        q.document(None, old.unwrap());
        drop(tx);
        barrier();
        q.kick();
        barrier();
        let (ticket, worker) = rx.try_recv().unwrap();
        assert_eq!(ticket, 35);
        assert_ne!(worker, caller);
        assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        assert!(q.shares.lock().unwrap().is_empty());
        assert_eq!(q.remote.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn a_blocked_close_releases_the_table_lock_and_never_queues_a_second_copy() {
        let q = FileReleases::new(Pool::new(1, 2, LINGER).keeping_for_local(1), 4);
        let group = r"\\synthetic\blocked";
        let caller = current().id();
        let (started, ready) = channel();
        let (release, resume) = channel();
        let first = paged(group, Mutex::new(Hold { caller, started, resume }));
        q.admit(&first).unwrap();
        drop(first);
        q.kick();
        let blocked = ready.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_ne!(blocked, caller);
        assert!(q.shares.try_lock().unwrap().is_empty());
        let (tx, rx) = channel();
        let second = paged(group, Ticket(2, tx.clone()));
        q.admit(&second).unwrap();
        drop(second);
        for _ in 0..8 {
            q.kick();
            assert_eq!(q.remote.load(Ordering::Relaxed), 2);
            assert_eq!(q.shares.lock().unwrap().len(), 1);
        }
        q.submit("c:", Ticket(1, tx));
        let (n, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 1);
        assert_ne!(worker, caller);
        assert_ne!(worker, blocked);
        drop(release);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().0, 2);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Err(mpsc::RecvTimeoutError::Disconnected));
        assert!(q.shares.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_share_close_keeps_ownership_until_a_worker_can_take_it() {
        static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
        ATTEMPTS.store(0, Ordering::Relaxed);
        fn transient(job: Job) -> io::Result<()> {
            if ATTEMPTS.fetch_add(1, Ordering::Relaxed) == 0 {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(job)
        }
        let q = FileReleases::new(Pool::with_spawner(1, 1, LINGER, transient), 2);
        let (tx, rx) = channel();
        starved(|| {
            for n in 0..2 {
                let src = paged(r"\\synthetic\busy", Ticket(n, tx.clone()));
                q.admit(&src).unwrap();
                let doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
                q.document(None, (doc, src));
            }
            q.kick();
        });
        drop(tx);
        assert_eq!(ATTEMPTS.load(Ordering::Relaxed), 0);
        q.kick();
        assert_eq!(ATTEMPTS.load(Ordering::Relaxed), 1);
        assert_eq!(q.shares.lock().unwrap().len(), 2);
        assert_eq!(q.remote.load(Ordering::Relaxed), 0);
        assert!(rx.try_recv().is_err());
        q.kick();
        let mut seen = vec![];
        while let Ok((n, worker)) = rx.recv_timeout(Duration::from_secs(10)) {
            assert_ne!(worker, current().id());
            seen.push(n);
        }
        seen.sort_unstable();
        assert_eq!(seen, [0, 1]);
        assert!(q.shares.lock().unwrap().is_empty());
    }

    #[test]
    fn a_share_loaded_into_memory_returns_its_reservation_while_still_open() {
        let mut q = FileReleases::new(Pool::new(1, 2, LINGER).keeping_for_local(1), 1);
        q.max_sources = 1;
        let (tx, rx) = channel();
        let first = paged(r"\\synthetic\old", Ticket(1, tx.clone()));
        q.admit(&first).unwrap();
        first.load_all(&Default::default()).unwrap();
        assert!(first.share_group().is_none());
        q.kick();
        assert!(q.shares.lock().unwrap().is_empty());
        let next = paged(r"\\synthetic\new", Ticket(2, tx));
        q.admit(&next).unwrap();
        drop(next);
        q.kick();
        let (n, worker) = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(n, 2);
        assert_ne!(worker, current().id());
        drop(first);
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).unwrap().0, 1);
    }

    #[test]
    fn releases_synchronously_when_no_worker_can_be_started() {
        let (tx, rx) = channel();
        let q = FileReleases::new(Pool::new(1, 1, LINGER), 1);
        starved(|| q.submit("", Ticket(1, tx)));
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
        q.offer(Sources::default(), Blocked(hold, tx, caller), drop);
        assert_ne!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), caller);
        let (gone, done) = channel();
        let producer = q.clone();
        let sender = std::thread::spawn(move || {
            producer.offer(Sources::default(), Ticket(1, gone.clone()), |r| send.send(r).unwrap());
            producer.offer(Sources::default(), Ticket(2, gone), |r| send.send(r).unwrap());
        });
        let thread = sender.thread().id();
        drop(receive.recv_timeout(Duration::from_secs(10)).unwrap());
        assert_eq!(done.recv_timeout(Duration::from_secs(10)).unwrap(), (1, thread));
        let mut live = None;
        receive.recv_timeout(Duration::from_secs(10)).unwrap().dispatch(|ticket| live = Some(ticket));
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
        REFUSE.store(true, Ordering::Relaxed);
        fn transient(f: Job) -> io::Result<()> {
            if REFUSE.swap(false, Ordering::Relaxed) {
                return Err(io::ErrorKind::WouldBlock.into());
            }
            start(f)
        }
        let q = Arc::new(Releases::new(Pool::with_spawner(1, 1, LINGER, transient), 2));
        let (tx, rx) = channel();
        q.offer(Sources::default(), Ticket(1, tx.clone()), drop);
        starved(|| q.offer(Sources::default(), Ticket(2, tx), drop));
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
        CALLS.store(0, Ordering::Relaxed);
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
        q.offer(Sources::default(), Ticket(8, tx), drop);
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
