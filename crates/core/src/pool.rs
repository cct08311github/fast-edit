//! Background jobs on a bounded number of threads, with a limit for each drive or share
//! to leave other groups room to run when threads are available. Threads are started
//! when there is work and end after a while without it.
use crate::watchplan;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

pub type Job = Box<dyn FnOnce() + Send>;
/// Starts a thread, or says why it cannot.
pub type Spawner = fn(Job) -> io::Result<()>;

fn start_thread(f: Job) -> io::Result<()> {
    std::thread::Builder::new().spawn(f).map(|_| ())
}

struct Queued {
    id: u64,
    group: String,
    tag: u64,
    job: Job,
}
#[derive(Default)]
struct State {
    queue: VecDeque<Queued>,
    running: HashMap<String, usize>,
    threads: usize,
    // Workers that have yet to enter work(). True once the spawner
    // has confirmed the start. A worker can also enter before it returns.
    starting: HashMap<u64, bool>,
    next: u64,
}
struct Inner {
    state: Mutex<State>,
    wake: Condvar,
    per_group: usize,
    total: usize,
    /// Of `total`, held back from network shares.
    reserve: usize,
    linger: Duration,
    spawn: Spawner,
}
#[derive(Clone)]
pub struct Pool(Arc<Inner>);

impl Inner {
    fn shares(&self) -> usize {
        self.total - self.reserve
    }
}

impl State {
    fn ticket(&mut self) -> u64 {
        self.next = self.next.wrapping_add(1);
        self.next
    }

    fn has_worker(&self) -> bool {
        self.threads > self.starting.len() || self.starting.values().any(|&confirmed| confirmed)
    }

    /// How many more jobs of network shares may run, all shares together.
    fn shares_left(&self, shares: usize) -> usize {
        let busy: usize = self.running.iter().filter(|(g, _)| watchplan::is_share(g)).map(|(_, n)| n).sum();
        shares.saturating_sub(busy)
    }
    /// Jobs that a free thread could take up now.
    fn ready(&self, per_group: usize, shares: usize) -> usize {
        let mut waiting: HashMap<&str, usize> = HashMap::new();
        for q in &self.queue {
            *waiting.entry(&q.group).or_default() += 1;
        }
        let (mut local, mut remote) = (0, 0);
        for (g, n) in waiting {
            let n = n.min(per_group.saturating_sub(self.running.get(g).copied().unwrap_or(0)));
            if watchplan::is_share(g) {
                remote += n;
            } else {
                local += n;
            }
        }
        local + remote.min(self.shares_left(shares))
    }
    /// Threads with nothing in hand: waiting, or still starting.
    fn free(&self) -> usize {
        self.threads - self.running.values().sum::<usize>()
    }
    fn take(&mut self, per_group: usize, shares: usize) -> Option<Queued> {
        let left = self.shares_left(shares);
        let fits = |q: &Queued| self.running.get(&q.group).is_none_or(|&n| n < per_group) && (left > 0 || !watchplan::is_share(&q.group));
        let i = self.queue.iter().position(fits)?;
        let q = self.queue.remove(i)?;
        *self.running.entry(q.group.clone()).or_default() += 1;
        Some(q)
    }
}

impl Pool {
    pub fn new(per_group: usize, total: usize, linger: Duration) -> Pool {
        Pool::with_spawner(per_group, total, linger, start_thread)
    }
    pub fn with_spawner(per_group: usize, total: usize, linger: Duration, spawn: Spawner) -> Pool {
        let state = Mutex::new(State::default());
        Pool(Arc::new(Inner { state, wake: Condvar::new(), per_group: per_group.max(1), total: total.max(1), reserve: 0, linger, spawn }))
    }

    /// Keeps `n` of the threads out of reach of network shares, so that however many of
    /// them stop answering, local disks still have slots. Call before cloning the pool
    /// or submitting the first job. Shared pools keep their existing reservation.
    /// A mapped drive letter looks local here and has only its own group limit.
    pub fn keeping_for_local(mut self, n: usize) -> Pool {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.reserve = n.min(inner.total - 1);
        }
        self
    }

    /// Success means accepted, even if starting an extra worker failed and all
    /// existing workers are busy. The owner should call [`Self::kick`] periodically
    /// to retry starting workers. Only resubmit on error, when the job was not kept.
    pub fn submit(&self, group: &str, tag: u64, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let inner = &self.0;
        let mut s = inner.state.lock().unwrap();
        let required = !s.has_worker();
        // Waiting for another in-flight spawner could deadlock a callback.
        // Never promise its caller's job to a worker that may not start.
        if required && s.threads == inner.total {
            drop(s);
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let id = s.ticket();
        s.queue.push_back(Queued { id, group: group.to_string(), tag, job: Box::new(job) });
        inner.wake.notify_one();
        self.grow(s, id, required)
    }

    /// Reserve under the lock, then call the spawner without it. The worker
    /// itself and a successful return can both confirm a reservation.
    fn grow(&self, mut s: MutexGuard<'_, State>, id: u64, required: bool) -> io::Result<()> {
        let inner = &self.0;
        if !required && (s.threads == inner.total || s.ready(inner.per_group, inner.shares()) <= s.free()) {
            return Ok(());
        }
        s.threads += 1;
        s.starting.insert(id, false);
        drop(s);

        let pool = self.clone();
        let result = catch_unwind(AssertUnwindSafe(|| (inner.spawn)(Box::new(move || pool.work(id)))))
            .unwrap_or_else(|_| Err(io::Error::other("thread spawner panicked")));
        let mut s = inner.state.lock().unwrap();
        if result.is_ok() {
            if let Some(confirmed) = s.starting.get_mut(&id) {
                *confirmed = true;
            }
        } else if s.starting.remove(&id).is_some() {
            s.threads -= 1;
            // Another worker may already have taken this job. A promotion
            // may also have changed its place in the queue.
            if !s.has_worker() {
                if let Some(i) = s.queue.iter().position(|q| q.id == id) {
                    let unused = s.queue.remove(i);
                    drop(s);
                    drop(unused);
                    return result;
                }
            }
        }
        // A confirmed worker can run anything still queued. The owner
        // can kick again if it is stuck elsewhere.
        drop(s);
        Ok(())
    }

    /// Tries again for work left waiting because no thread could be started.
    pub fn kick(&self) {
        let mut s = self.0.state.lock().unwrap();
        if !s.queue.is_empty() {
            let id = s.ticket();
            let _ = self.grow(s, id, false);
        }
    }

    /// Puts what is waiting under this tag ahead of everything else.
    pub fn promote(&self, tag: u64) {
        let mut s = self.0.state.lock().unwrap();
        let (first, rest): (VecDeque<_>, VecDeque<_>) = std::mem::take(&mut s.queue).into_iter().partition(|q| q.tag == tag);
        s.queue = first.into_iter().chain(rest).collect();
    }

    pub fn threads(&self) -> usize {
        self.0.state.lock().unwrap().threads
    }

    fn work(self, ticket: u64) {
        let inner = &self.0;
        let mut s = inner.state.lock().unwrap();
        // A failed start can race a late callback. Do not use a slot
        // that has already been released.
        if s.starting.remove(&ticket).is_none() {
            return;
        }
        loop {
            if let Some(q) = s.take(inner.per_group, inner.shares()) {
                drop(s);
                // A job that panics must not take its place in the limits with it. This
                // holds for tests only: the released program is built with
                // `panic = "abort"`, where a panic ends the whole program.
                let _ = catch_unwind(AssertUnwindSafe(q.job));
                s = inner.state.lock().unwrap();
                if let Some(n) = s.running.get_mut(&q.group) {
                    *n -= 1;
                    if *n == 0 {
                        s.running.remove(&q.group);
                    }
                }
                continue;
            }
            let (guard, wait) = inner.wake.wait_timeout(s, inner.linger).unwrap();
            s = guard;
            if wait.timed_out() && s.ready(inner.per_group, inner.shares()) == 0 {
                s.threads -= 1;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::sync::atomic::{AtomicBool, Ordering};

    thread_local! {
        static OWNER: RefCell<Option<Pool>> = const { RefCell::new(None) };
    }

    fn reentrant(_: Job) -> io::Result<()> {
        let pool = OWNER.with(|p| p.borrow().clone().unwrap());
        if pool.0.state.try_lock().is_err() {
            return Err(io::Error::other("locked"));
        }
        assert_eq!(pool.threads(), 1);
        pool.promote(2);
        pool.kick();
        // This is the last slot. No other worker is known to have started.
        let nested = pool.submit("other", 2, || panic!("a refused job must not run"));
        assert_eq!(nested.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        Err(io::ErrorKind::PermissionDenied.into())
    }

    #[test]
    fn a_spawner_and_a_rejected_capture_can_reenter_the_pool() {
        struct Released(Pool, Arc<AtomicBool>);
        impl Drop for Released {
            fn drop(&mut self) {
                self.1.store(self.0.0.state.try_lock().is_ok(), Ordering::Relaxed);
            }
        }
        let pool = Pool::with_spawner(1, 1, Duration::ZERO, reentrant);
        OWNER.with(|p| *p.borrow_mut() = Some(pool.clone()));
        let released = Arc::new(AtomicBool::new(false));
        let value = Released(pool.clone(), released.clone());
        let err = pool.submit("a", 1, move || drop(value)).unwrap_err();
        OWNER.with(|p| p.borrow_mut().take());
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(released.load(Ordering::Relaxed));
        assert_eq!(pool.threads(), 0);
        assert!(pool.0.state.lock().unwrap().queue.is_empty());
    }

    #[test]
    fn a_panicking_spawner_gives_back_the_slot_and_does_not_poison_the_pool() {
        fn start(_: Job) -> io::Result<()> {
            panic!("expected failure");
        }
        let pool = Pool::with_spawner(1, 1, Duration::ZERO, start);
        for _ in 0..2 {
            assert!(pool.submit("a", 0, || {}).is_err());
            assert_eq!(pool.threads(), 0);
            assert!(pool.0.state.lock().unwrap().queue.is_empty());
        }
    }

    #[test]
    fn a_late_callback_cannot_run_under_a_cancelled_reservation() {
        static LATE: Mutex<Option<Job>> = Mutex::new(None);
        fn delayed(f: Job) -> io::Result<()> {
            *LATE.lock().unwrap() = Some(f);
            Err(io::ErrorKind::Interrupted.into())
        }
        let pool = Pool::with_spawner(1, 1, Duration::ZERO, delayed);
        assert!(pool.submit("a", 1, || {}).is_err());
        let late = LATE.lock().unwrap().take().unwrap();
        late();
        assert_eq!(pool.threads(), 0);
        assert!(pool.0.state.lock().unwrap().queue.is_empty());
    }

    #[test]
    fn concurrent_start_failures_remove_their_own_job_even_after_promotion() {
        static TOGETHER: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
        fn refuse(_: Job) -> io::Result<()> {
            let pool = OWNER.with(|p| p.borrow().clone().unwrap());
            let mut n = TOGETHER.0.lock().unwrap();
            *n += 1;
            TOGETHER.1.notify_all();
            let (n, _) = TOGETHER.1.wait_timeout_while(n, Duration::from_secs(5), |n| *n < 2).unwrap();
            if *n < 2 {
                return Err(io::Error::other("spawners did not overlap"));
            }
            drop(n);
            pool.promote(2);
            Err(io::ErrorKind::PermissionDenied.into())
        }
        let pool = Pool::with_spawner(2, 2, Duration::ZERO, refuse);
        std::thread::scope(|s| {
            for tag in 1..=2 {
                let pool = pool.clone();
                s.spawn(move || {
                    OWNER.with(|p| *p.borrow_mut() = Some(pool.clone()));
                    let error = pool.submit("a", tag, || {}).unwrap_err();
                    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
                });
            }
        });
        assert_eq!(pool.threads(), 0);
        assert!(pool.0.state.lock().unwrap().queue.is_empty());
    }
}
