//! Notices when another program changes, cuts or replaces an open file. Every drive or
//! share has a thread of its own, so that a server that does not answer holds up only
//! its own files, and never more than that one thread.
use crate::app::deliver;
use crate::files::Stamp;
use crate::tab::Version;
use fastedit_core::watchplan::{self, BACK, FRONT};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::Instant;

struct File {
    token: u64,
    path: PathBuf,
    was: Stamp,
    group: String,
    due: Instant,
}
#[derive(Default)]
struct Watched {
    /// By tab.
    files: HashMap<u64, File>,
    /// Groups that have a thread, whether it is waiting or stuck.
    threads: HashSet<String>,
    front: u64,
}
static WATCHED: Mutex<Option<Watched>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn with<R>(f: impl FnOnce(&mut Watched) -> R) -> R {
    f(WATCHED.lock().unwrap().get_or_insert_with(Default::default))
}

pub fn watch(tab: u64, token: u64, path: PathBuf, was: Stamp) {
    let group = watchplan::group(&path.to_string_lossy());
    with(|w| {
        let due = Instant::now() + if w.front == tab { FRONT } else { BACK };
        w.files.insert(tab, File { token, path, was, group: group.clone(), due });
        if w.threads.insert(group.clone()) {
            std::thread::spawn(move || run(group));
        }
    });
    WAKE.notify_all();
}
pub fn unwatch(tab: u64) {
    with(|w| w.files.remove(&tab));
    WAKE.notify_all();
}
/// The tab now on screen is looked at without waiting for its turn.
pub fn focus(tab: u64) {
    with(|w| {
        w.front = tab;
        if let Some(f) = w.files.get_mut(&tab) {
            f.due = Instant::now();
        }
    });
    WAKE.notify_all();
}

/// Sleeps until a file of this group is due. `None` when the group has none left.
fn next(group: &str) -> Option<(u64, u64, PathBuf, Stamp)> {
    let mut lock: MutexGuard<Option<Watched>> = WATCHED.lock().unwrap();
    loop {
        let w = lock.get_or_insert_with(Default::default);
        let front = w.front;
        let now = Instant::now();
        // Of those already due, the one on screen goes first.
        let soonest = w.files.iter().filter(|f| f.1.group == group).min_by_key(|(&tab, f)| (f.due.max(now), tab != front, f.due));
        let Some((&tab, f)) = soonest else {
            w.threads.remove(group);
            return None;
        };
        if f.due <= now {
            return Some((tab, f.token, f.path.clone(), f.was));
        }
        let pause = f.due - now;
        lock = WAKE.wait_timeout(lock, pause).unwrap().0;
    }
}

fn run(group: String) {
    // Longer than usual while the drive or server does not answer.
    let mut wait = FRONT;
    while let Some((tab, token, path, was)) = next(&group) {
        let found = Stamp::of_path(&path);
        let away = found.as_ref().is_err_and(|e| e.raw_os_error().is_some_and(watchplan::unreachable));
        let note = match found {
            Ok(now) if now == was => None,
            Ok(now) if now.id != was.id => Some("檔案已被換成另一個新檔"),
            Ok(now) if now.len > was.len => Some("檔案有新增內容"),
            Ok(now) if now.len < was.len => Some("檔案已被截短"),
            Ok(_) => Some("檔案已被其他程式修改"),
            Err(e) if !away && e.kind() == std::io::ErrorKind::NotFound => Some("檔案已被移除或改名"),
            Err(_) => Some("目前連不上這個檔案"),
        };
        let current = with(|w| {
            let now = Instant::now();
            let back = wait > FRONT;
            wait = if away { watchplan::longer(wait) } else { FRONT };
            // One attempt speaks for the whole group, both ways.
            for f in w.files.values_mut().filter(|f| f.group == group) {
                if away {
                    f.due = now + wait;
                } else if back {
                    f.due = now;
                }
            }
            let front = w.front == tab;
            // The file may have been saved or replaced while we were looking.
            let Some(f) = w.files.get_mut(&tab).filter(|f| (f.token, f.was) == (token, was)) else { return false };
            if !away {
                f.due = now + if front { FRONT } else { BACK };
            }
            true
        });
        if !current {
            continue;
        }
        deliver(tab, Version::Content(token), move |a, i| {
            let buf = &mut a.tabs[i].buf;
            if buf.stamp == Some(was) && buf.external != note {
                buf.external = note;
                a.stats.external_at = note.map(|_| Instant::now());
            }
        });
    }
}
