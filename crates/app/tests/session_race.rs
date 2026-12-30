//! Real windows racing for the one session. Built only with `test-hooks`,
//! which keeps their state away from the user's. The pipe's name cannot be
//! changed, so this refuses to run while a FastEdit is open.
#![cfg(all(windows, feature = "test-hooks", not(feature = "bench")))]
mod support;
use fast_protocol::{ask, Action, Answer, Code, Failed, FileRef, Files, Program, Request};
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

fn status(path: &Path) -> Result<Answer, Failed> {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let id = format!("race-{}", ASKED.fetch_add(1, Ordering::Relaxed));
    let action = Action::Status(Files { files: vec![FileRef::new(path.to_str().unwrap())] });
    let program = Path::new(env!("CARGO_BIN_EXE_fastedit"));
    ask(Program::FastEdit, program, &Request { id, action })
}

/// The requested file becomes the active tab after the second failed lock attempt.
fn opened_early(pid: u32) -> bool {
    let mut previous = None;
    for _ in 0..64 {
        // SAFETY: both strings have static storage. A disappearing window is a miss.
        let Ok(hwnd) = (unsafe { FindWindowExW(None, previous, w!("FastEditMain"), w!("asked.txt - FastEdit")) }) else {
            return false;
        };
        let mut owner = 0;
        // SAFETY: owner is writable for the duration of this call.
        if unsafe { GetWindowThreadProcessId(hwnd, Some(&mut owner)) } != 0 && owner == pid {
            return true;
        }
        previous = Some(hwnd);
    }
    false
}

/// Only programs started here are ever ended.
#[derive(Default)]
struct Started {
    children: Vec<Child>,
    signals: Vec<mpsc::Receiver<()>>,
    readers: Vec<std::thread::JoinHandle<()>>,
}
impl Drop for Started {
    fn drop(&mut self) {
        for child in &mut self.children {
            drop(support::ChildGuard(child));
        }
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

impl Started {
    fn add(&mut self, workspace: &support::Workspace, args: &[&Path]) {
        let child = workspace.command().args(args).env("FASTEDIT_TEST_LEASE", "1")
            .stderr(Stdio::piped()).spawn().unwrap();
        self.children.push(child);
        let mut pipe = self.children.last_mut().unwrap().stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        self.signals.push(rx);
        self.readers.push(std::thread::spawn(move || {
            let mut signal = [0; 6];
            if pipe.read_exact(&mut signal).is_ok() && &signal == b"LEASED" {
                let _ = tx.send(());
            }
        }));
    }

    fn running(&mut self) -> Vec<usize> {
        self.children.iter_mut().enumerate().filter_map(|(i, c)| {
            if let Some(exit) = c.try_wait().unwrap() {
                assert!(exit.success(), "contender {i} failed: {exit}");
                None
            } else {
                Some(i)
            }
        }).collect()
    }

    // Probing the lock while the window is trying to acquire it can
    // itself make the attempt fail. Wait on the test-only pipe first.
    fn leased(&mut self) {
        let running = self.running();
        assert_eq!(running.len(), 1);
        self.signals[running[0]].recv_timeout(PHASE).expect("no session was taken");
        assert_eq!(self.running(), running);
    }
}

fn exclusive(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().read(true).write(true).share_mode(0).open(path)
}

fn held(path: &Path) -> bool {
    exclusive(path).err().is_some_and(|e| e.raw_os_error() == Some(32))
}

const PHASE: Duration = Duration::from_secs(12);

#[test]
fn endpoint_wait_covers_all_eight_race_phases_and_cleanup() {
    let budget = Duration::from_millis(support::endpoint::WAIT_MS.into());
    assert!(budget >= PHASE * 8 + Duration::from_secs(30));
    assert!(budget <= Duration::from_secs(180));
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = Instant::now() + PHASE;
    while !done() {
        assert!(Instant::now() < end, "{what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_probe_without_a_listener_does_not_launch_a_window_or_read_a_session() {
    let _cold = support::cold();
    let area = support::Workspace::new("no-window");
    assert!(matches!(status(&area.0.join("probe.txt")), Err(Failed::NotRunning)));
    assert!(!area.0.join("FastEdit").try_exists().unwrap());
    drop(support::reserve_endpoint().unwrap());
}

#[test]
fn only_one_window_takes_the_session_and_it_waits_for_a_busy_one() {
    let _cold = support::cold();
    // A relative target dir leaves `/` in this path, which the protocol refuses.
    let workspace = support::Workspace::new("race");
    let base = workspace.0.clone();
    let lock = base.join(r"FastEdit\state\session.lock");
    let file = base.join("asked.txt");
    std::fs::write(&file, b"sample").unwrap();

    // The first run makes the private state folder.
    let mut first = Started::default();
    first.add(&workspace, &[]);
    first.leased();
    assert!(held(&lock));
    drop(first);

    let mut kept = None;
    until("the lock was not released", || {
        kept = exclusive(&lock).ok();
        kept.is_some()
    });
    let mut waiting = Started::default();
    waiting.add(&workspace, &[&file]);
    until("the requested file did not open while the lock was held", || opened_early(waiting.children[0].id()));
    assert_eq!(status(&file).unwrap().code, Code::ACTION);
    assert_eq!(waiting.running(), [0]);
    assert!(matches!(waiting.signals[0].try_recv(), Err(mpsc::TryRecvError::Empty)));
    drop(kept);
    waiting.leased();
    assert!(opened_early(waiting.children[0].id()), "the requested file did not stay open");
    assert_eq!(status(&file).unwrap().code, Code::ACTION);
    assert!(held(&lock), "a briefly held session was given up");
    drop(waiting);

    until("the lock was not released", || exclusive(&lock).is_ok());
    let mut race = Started::default();
    for _ in 0..5 {
        race.add(&workspace, &[]);
    }
    until("expected one remaining window", || race.running().len() == 1);
    race.leased();
    assert_eq!(status(&file).unwrap().code, Code::ACTION);
    assert!(held(&lock), "the remaining window has no session");
    drop(race);
    until("the last window did not release its lock", || exclusive(&lock).is_ok());
}
