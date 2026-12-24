use fastedit_core::pool::{Job, Pool};
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const SOON: Duration = Duration::from_secs(5);

/// Jobs that report their start and then wait to be let go.
struct Held {
    started: (Sender<&'static str>, Receiver<&'static str>),
    release: Sender<()>,
    wait: Arc<Mutex<Receiver<()>>>,
}
impl Held {
    fn new() -> Held {
        let (release, wait) = channel();
        Held { started: channel(), release, wait: Arc::new(Mutex::new(wait)) }
    }
    fn add(&self, pool: &Pool, group: &'static str, tag: u64, name: &'static str) {
        let (started, wait) = (self.started.0.clone(), self.wait.clone());
        let job = move || {
            started.send(name).unwrap();
            let _ = wait.lock().unwrap().recv();
        };
        pool.submit(group, tag, job).unwrap();
    }
    fn next(&self) -> &'static str {
        self.started.1.recv_timeout(SOON).expect("a job starts")
    }
    fn none_starts(&self) {
        assert!(self.started.1.recv_timeout(Duration::from_millis(100)).is_err());
    }
}
fn until(mut f: impl FnMut() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < SOON);
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_stuck_share_holds_up_only_its_own() {
    let pool = Pool::new(4, 32, Duration::from_millis(50));
    let held = Held::new();
    for _ in 0..10 {
        held.add(&pool, r"\\server\share", 0, "stuck");
    }
    for _ in 0..4 {
        assert_eq!(held.next(), "stuck");
    }
    held.none_starts();
    assert_eq!(pool.threads(), 4);
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    pool.submit("c:", 0, move || d.store(true, Ordering::SeqCst)).unwrap();
    until(|| done.load(Ordering::SeqCst));
    // Once released the rest runs, and then no thread stays.
    for _ in 0..10 {
        held.release.send(()).unwrap();
    }
    for _ in 0..6 {
        assert_eq!(held.next(), "stuck");
    }
    until(|| pool.threads() == 0);
}

#[test]
fn the_total_is_limited_too() {
    let pool = Pool::new(2, 3, Duration::from_millis(50));
    let held = Held::new();
    for group in ["a:", "b:", "c:", "d:"] {
        held.add(&pool, group, 0, group);
    }
    let mut first = [held.next(), held.next(), held.next()];
    first.sort_unstable();
    assert_eq!(first, ["a:", "b:", "c:"]);
    held.none_starts();
    held.release.send(()).unwrap();
    assert_eq!(held.next(), "d:");
    for _ in 0..3 {
        held.release.send(()).unwrap();
    }
    until(|| pool.threads() == 0);
}

#[test]
fn what_is_wanted_first_can_be_moved_ahead() {
    let pool = Pool::new(1, 1, Duration::from_millis(50));
    let held = Held::new();
    for (tag, name) in [(1, "running"), (2, "second"), (3, "third"), (4, "wanted")] {
        held.add(&pool, "c:", tag, name);
    }
    assert_eq!(held.next(), "running");
    pool.promote(4);
    for name in ["wanted", "second", "third"] {
        held.release.send(()).unwrap();
        assert_eq!(held.next(), name);
    }
    held.release.send(()).unwrap();
}

#[test]
fn a_panic_does_not_keep_its_place() {
    let pool = Pool::new(1, 1, Duration::from_millis(50));
    pool.submit("c:", 0, || panic!("expected by this test")).unwrap();
    let done = Arc::new(AtomicBool::new(false));
    let d = done.clone();
    pool.submit("c:", 0, move || d.store(true, Ordering::SeqCst)).unwrap();
    until(|| done.load(Ordering::SeqCst));
}

static REFUSE: AtomicBool = AtomicBool::new(true);
fn refusing(f: Job) -> io::Result<()> {
    if REFUSE.load(Ordering::SeqCst) {
        return Err(io::Error::other("no more threads"));
    }
    std::thread::Builder::new().spawn(f).map(|_| ())
}

#[test]
fn without_a_thread_the_job_is_refused_and_forgotten() {
    let pool = Pool::with_spawner(2, 2, Duration::from_millis(50), refusing);
    let ran = Arc::new(AtomicUsize::new(0));
    let job = |n: usize| {
        let ran = ran.clone();
        move || {
            ran.fetch_add(n, Ordering::SeqCst);
        }
    };
    assert!(pool.submit("c:", 0, job(1)).is_err());
    assert_eq!(pool.threads(), 0);
    REFUSE.store(false, Ordering::SeqCst);
    pool.submit("c:", 0, job(10)).unwrap();
    until(|| ran.load(Ordering::SeqCst) == 10);
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(ran.load(Ordering::SeqCst), 10);
}
