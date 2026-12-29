//! Real windows racing for the one session. Built only with `test-hooks`,
//! which keeps their state away from the user's. The pipe's name cannot be
//! changed, so this refuses to run while a FastEdit is open.
#![cfg(all(windows, feature = "test-hooks", not(feature = "bench")))]
mod support;
use fast_protocol::{ask, Action, Answer, Code, FileRef, Files, Program, Request};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::Path;
use std::process::Child;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};
use windows::core::w;
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

fn status(path: &Path) -> Result<Answer, String> {
    static ASKED: AtomicU32 = AtomicU32::new(0);
    let id = format!("race-{}", ASKED.fetch_add(1, Ordering::Relaxed));
    let action = Action::Status(Files { files: vec![FileRef::new(path.to_str().unwrap())] });
    let program = Path::new(env!("CARGO_BIN_EXE_fastedit"));
    ask(Program::FastEdit, program, &Request { id, action }).map_err(|e| format!("not sent: {e:?}"))
}

// Avoid probing the lock while a window is trying to acquire it. Even
// a very short exclusive open can make the real attempt fail.
fn ready(path: &Path) -> bool {
    status(path).is_ok_and(|a| a.code == Code::TAKEN)
}

/// Whether the running window has the file among its tabs, or what it answered instead.
fn open(path: &Path) -> Result<(), String> {
    match status(path) {
        Ok(a) if a.code == Code::TAKEN && a.result.get("states").is_some_and(|s| s[0] == "open") => Ok(()),
        Ok(a) => Err(format!("code {:?}, states {:?}", a.code, a.result.get("states"))),
        Err(e) => Err(e),
    }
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
struct Started(Vec<Child>);
impl Drop for Started {
    fn drop(&mut self) {
        for child in &mut self.0 {
            drop(support::ChildGuard(child));
        }
    }
}

impl Started {
    fn add(&mut self, workspace: &support::Workspace, args: &[&Path]) {
        let child = workspace.command().args(args).spawn().unwrap();
        self.0.push(child);
    }

    fn running(&mut self) -> usize {
        self.0.iter_mut().filter_map(|c| c.try_wait().unwrap().is_none().then_some(())).count()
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
    assert!(!ready(&area.0.join("probe.txt")));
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
    let mut first = Started(Vec::new());
    first.add(&workspace, &[]);
    until("no session was taken", || ready(&file));
    assert!(held(&lock));
    drop(first);

    let mut kept = None;
    until("the lock was not released", || {
        kept = exclusive(&lock).ok();
        kept.is_some()
    });
    let mut waiting = Started(Vec::new());
    waiting.add(&workspace, &[&file]);
    until("the requested file did not open while the lock was held", || opened_early(waiting.0[0].id()));
    assert_eq!(status(&file).unwrap().code, Code::BUSY);
    assert_eq!(waiting.running(), 1);
    drop(kept);
    let mut last;
    let end = Instant::now() + PHASE;
    while {
        last = open(&file);
        last.is_err()
    } {
        assert!(Instant::now() < end, "the file asked for was not opened: {last:?}");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(held(&lock), "a briefly held session was given up");
    drop(waiting);

    until("the lock was not released", || exclusive(&lock).is_ok());
    let mut race = Started(Vec::new());
    for _ in 0..5 {
        race.add(&workspace, &[]);
    }
    until("more than one window stayed", || race.running() == 1);
    until("the remaining window is not ready", || ready(&file));
    assert!(held(&lock), "the remaining window has no session");
    drop(race);
    until("the last window did not release its lock", || exclusive(&lock).is_ok());
}
