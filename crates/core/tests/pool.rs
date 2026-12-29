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
fn dropping_the_last_handle_keeps_accepted_work_and_an_unknown_tag_preserves_order() {
    let pool = Pool::new(1, 1, Duration::from_millis(50));
    let held = Held::new();
    held.add(&pool, "c:", 1, "running");
    assert_eq!(held.next(), "running");
    let (send, receive) = channel();
    for tag in [3, 2, 4] {
        let send = send.clone();
        pool.submit("c:", tag, move || send.send(tag).unwrap()).unwrap();
    }
    drop(send);
    pool.promote(99);
    // Do not let a regression that joins the blocked worker stall the test.
    let (dropped, done) = channel();
    let thread = std::thread::spawn(move || {
        drop(pool);
        dropped.send(()).unwrap();
    });
    done.recv_timeout(SOON).unwrap();
    thread.join().unwrap();
    held.release.send(()).unwrap();
    for tag in [3, 2, 4] {
        assert_eq!(receive.recv_timeout(SOON).unwrap(), tag);
    }
    assert_eq!(receive.recv_timeout(SOON), Err(std::sync::mpsc::RecvTimeoutError::Disconnected));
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

#[test]
fn stuck_shares_leave_room_for_local_disks() {
    let pool = Pool::new(2, 6, Duration::from_millis(50)).keeping_for_local(2);
    let held = Held::new();
    for group in [r"\\a\x", r"\\b\x", r"\\c\x", r"\\d\x"] {
        held.add(&pool, group, 0, "share");
        held.add(&pool, group, 0, "share");
    }
    // Eight are waiting, but shares get four of the six threads.
    for _ in 0..4 {
        assert_eq!(held.next(), "share");
    }
    held.none_starts();
    held.add(&pool, "c:", 0, "local");
    assert_eq!(held.next(), "local");
    held.add(&pool, "d:", 0, "local too");
    assert_eq!(held.next(), "local too");
    for _ in 0..10 {
        held.release.send(()).unwrap();
    }
    for _ in 0..4 {
        assert_eq!(held.next(), "share");
    }
    until(|| pool.threads() == 0);
}

static SECOND: AtomicBool = AtomicBool::new(true);
static STARTS: AtomicUsize = AtomicUsize::new(0);
/// Gives one thread, then none while `SECOND` is set.
fn one_only(f: Job) -> io::Result<()> {
    if STARTS.fetch_add(1, Ordering::SeqCst) > 0 && SECOND.load(Ordering::SeqCst) {
        return Err(io::Error::other("no more threads"));
    }
    std::thread::Builder::new().spawn(f).map(|_| ())
}

#[test]
fn work_waiting_behind_a_stuck_thread_is_tried_again() {
    let pool = Pool::with_spawner(1, 4, Duration::from_millis(50), one_only).keeping_for_local(1);
    let held = Held::new();
    held.add(&pool, r"\\stuck\x", 0, "stuck");
    assert_eq!(held.next(), "stuck");
    held.add(&pool, "c:", 0, "local");
    assert_eq!(STARTS.load(Ordering::SeqCst), 2);
    held.none_starts();
    pool.kick();
    assert_eq!(STARTS.load(Ordering::SeqCst), 3);
    held.none_starts();
    SECOND.store(false, Ordering::SeqCst);
    pool.kick();
    assert_eq!(held.next(), "local");
    assert_eq!(STARTS.load(Ordering::SeqCst), 4);
    pool.kick();
    assert_eq!(STARTS.load(Ordering::SeqCst), 4);
    for _ in 0..2 {
        held.release.send(()).unwrap();
    }
    until(|| pool.threads() == 0);
}
