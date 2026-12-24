//! Background jobs on a bounded number of threads, with a limit for each drive or share
//! so that one that does not answer holds up only its own. Threads are started when there
//! is work and end after a while without it.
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
    linger: Duration,
    spawn: Spawner,
}
#[derive(Clone)]
pub struct Pool(Arc<Inner>);

impl State {
    /// Jobs that a free thread could take up now.
    fn ready(&self, per_group: usize) -> usize {
        let mut waiting: HashMap<&str, usize> = HashMap::new();
        for q in &self.queue {
            *waiting.entry(&q.group).or_default() += 1;
        }
        waiting.into_iter().map(|(g, n)| n.min(per_group.saturating_sub(self.running.get(g).copied().unwrap_or(0)))).sum()
    }
    /// Threads with nothing in hand: waiting, or still starting.
    fn free(&self) -> usize {
        self.threads - self.running.values().sum::<usize>()
    }
    fn take(&mut self, per_group: usize) -> Option<Queued> {
        let i = self.queue.iter().position(|q| self.running.get(&q.group).is_none_or(|&n| n < per_group))?;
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
        Pool(Arc::new(Inner { state, wake: Condvar::new(), per_group: per_group.max(1), total: total.max(1), linger, spawn }))
    }

    /// Queues a job. An error means no thread could be had for it, and it was not kept.
    pub fn submit(&self, group: &str, tag: u64, job: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let inner = &self.0;
        let mut s = inner.state.lock().unwrap();
        s.queue.push_back(Queued { group: group.to_string(), tag, job: Box::new(job) });
        if s.ready(inner.per_group) > s.free() && s.threads < inner.total {
            let pool = self.clone();
            match (inner.spawn)(Box::new(move || pool.work())) {
                Ok(()) => s.threads += 1,
                // With threads already there, one of them will get to it.
                Err(e) if s.threads == 0 => {
                    let unused = s.queue.pop_back();
                    drop(s);
                    drop(unused);
                    return Err(e);
                }
                Err(_) => {}
            }
        }
        inner.wake.notify_one();
        Ok(())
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
            if let Some(q) = s.take(inner.per_group) {
                drop(s);
                // A job that panics must not take its place in the limits with it.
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
            if wait.timed_out() && s.ready(inner.per_group) == 0 {
                s.threads -= 1;
                return;
            }
        }
    }
}
