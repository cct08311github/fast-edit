//! Background jobs on a bounded number of threads, with a limit for each drive or share
//! so that one that does not answer holds up only its own. Threads are started when there
//! is work and end after a while without it.
use crate::watchplan;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub type Job = Box<dyn FnOnce() + Send>;
/// Starts a thread, or says why it cannot.
pub type Spawner = fn(Job) -> io::Result<()>;

fn start_thread(f: Job) -> io::Result<()> {
    std::thread::Builder::new().spawn(f).map(|_| ())
}

struct Queued {
    group: String,
    tag: u64,
    job: Job,
}
#[derive(Default)]
struct State {
    queue: VecDeque<Queued>,
    running: HashMap<String, usize>,
    threads: usize,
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
    /// them stop answering, local disks are still served. To be called before the first
    /// job. A mapped drive letter cannot be told from a local one by its name and is not
    /// held to this; it still has its own limit.
    pub fn keeping_for_local(mut self, n: usize) -> Pool {
        if let Some(inner) = Arc::get_mut(&mut self.0) {
            inner.reserve = n.min(inner.total - 1);
        }
        self
    }

    /// Queues a job. An error means no thread could be had for it, and it was not kept.
    pub fn submit(&self, group: &str, tag: u64, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let inner = &self.0;
        let mut s = inner.state.lock().unwrap();
        s.queue.push_back(Queued { group: group.to_string(), tag, job: Box::new(job) });
        // With threads already there, one of them may get to it; if all of them are
        // stuck elsewhere, `kick` tries again.
        if let Err(e) = self.grow(&mut s) {
            if s.threads == 0 {
                let unused = s.queue.pop_back();
                drop(s);
                drop(unused);
                return Err(e);
            }
        }
        inner.wake.notify_one();
        Ok(())
    }

    /// Starts a thread if there is work that none of those there can take up.
    fn grow(&self, s: &mut State) -> io::Result<()> {
        let inner = &self.0;
        if s.ready(inner.per_group, inner.shares()) > s.free() && s.threads < inner.total {
            let pool = self.clone();
            (inner.spawn)(Box::new(move || pool.work()))?;
            s.threads += 1;
        }
        Ok(())
    }

    /// Tries again for work left waiting because no thread could be started. To be called
    /// now and then; it costs a lock when there is nothing to do.
    pub fn kick(&self) {
        let mut s = self.0.state.lock().unwrap();
        // One thread a call is enough: what it cannot take up gets another next time.
        let _ = self.grow(&mut s);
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

    fn work(self) {
        let inner = &self.0;
        let mut s = inner.state.lock().unwrap();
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
