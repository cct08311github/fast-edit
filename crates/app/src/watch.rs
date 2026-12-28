//! Notices when another program changes, cuts or replaces an open file. Every drive or
//! share has a thread of its own, so that a server that does not answer holds up only
//! its own files, and never more than that one thread.
use crate::app::deliver;
use crate::background;
use crate::files::Stamp;
use crate::tab::Version;
use fastedit_core::watchplan::{self, FRONT, GAP};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

struct File {
    token: u64,
    path: PathBuf,
    was: Stamp,
    local_only: bool,
    group: String,
    due: Instant,
    /// What the tab was last told; a new watch starts over.
    told: Option<&'static str>,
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

impl Watched {
    /// False if the group has no thread and none can be started.
    fn start(&mut self, group: &str) -> bool {
        if self.threads.contains(group) {
            return true;
        }
        let of = group.to_string();
        let ok = background::spawn(move || run(of)).is_ok();
        if ok {
            self.threads.insert(group.to_string());
        }
        ok
    }
    fn behind(&self, group: &str) -> Duration {
        watchplan::behind(self.files.values().filter(|f| f.group == group).count())
    }
}

pub const CHANGED: &str = "檔案已被其他程式修改";

/// False if the file cannot be watched for now.
pub fn watch(tab: u64, token: u64, path: PathBuf, was: Stamp, local_only: bool) -> bool {
    let group = watchplan::group(&path.to_string_lossy());
    let ok = with(|w| {
        let due = Instant::now() + if w.front == tab { FRONT } else { w.behind(&group) };
        w.files.insert(tab, File { token, path, was, local_only, group: group.clone(), due, told: None });
        w.start(&group)
    });
    WAKE.notify_all();
    if !ok {
        crate::diagnostics::failure(crate::diagnostics::Stage::Watch, None);
    }
    ok
}

/// Keep the warning separate from transient notices and content changes.
/// A retry for any file in the same group may have restored the watch.
pub fn unavailable(tab: u64, token: u64) -> bool {
    with(|w| {
        w.files
            .get(&tab)
            .is_some_and(|f| f.token == token && !w.threads.contains(&f.group))
    })
}

pub fn unwatch(tab: u64) {
    with(|w| w.files.remove(&tab));
    WAKE.notify_all();
}

#[cfg(test)]
pub(crate) fn registered(tab: u64, content: u64, path: &std::path::Path) -> bool {
    with(|w| w.files.get(&tab).is_some_and(|f| content == f.token && f.path == path))
}

/// The tab now on screen is looked at without waiting for its turn.
pub fn focus(tab: u64) {
    with(|w| {
        w.front = tab;
        if let Some(f) = w.files.get_mut(&tab) {
            f.due = Instant::now();
            // Tried again if no thread could be had before.
            let group = f.group.clone();
            w.start(&group);
        }
    });
    WAKE.notify_all();
}

/// Sleeps until a file of this group is due. `None` when the group has none left.
/// `last` is when a tab behind was last looked at, which sets their pace.
fn next(group: &str, last: &mut Instant) -> Option<(u64, u64, PathBuf, Stamp, bool)> {
    let mut lock: MutexGuard<Option<Watched>> = WATCHED.lock().unwrap();
    loop {
        let w = lock.get_or_insert_with(Default::default);
        let front = w.front;
        let now = Instant::now();
        let paced = *last + GAP;
        // The one on screen does not wait for the pace, and goes first of those due.
        let when = |tab: u64, f: &File| if tab == front { f.due } else { f.due.max(paced) };
        let soonest = w.files.iter().filter(|f| f.1.group == group).min_by_key(|(&tab, f)| (when(tab, f).max(now), tab != front, f.due));
        let Some((&tab, f)) = soonest else {
            w.threads.remove(group);
            return None;
        };
        let at = when(tab, f);
        if at <= now {
            if tab != front {
                *last = now;
            }
            return Some((tab, f.token, f.path.clone(), f.was, f.local_only));
        }
        lock = WAKE.wait_timeout(lock, at - now).unwrap().0;
    }
}

fn run(group: String) {
    // Longer than usual while the drive or server does not answer.
    let mut wait = FRONT;
    let mut last = Instant::now();
    while let Some((tab, token, path, was, local_only)) = next(&group, &mut last) {
        let found = Stamp::probe(&path, local_only);
        let away = found.as_ref().is_err_and(|e| e.raw_os_error().is_some_and(watchplan::unreachable));
        let note = match &found {
            Ok(now) if *now == was => None,
            Ok(now) if now.id != was.id => Some("檔案已被換成另一個新檔"),
            Ok(now) if now.len > was.len => Some("檔案有新增內容"),
            Ok(now) if now.len < was.len => Some("檔案已被截短"),
            Ok(_) => Some(CHANGED),
            Err(e) if !away && e.kind() == std::io::ErrorKind::NotFound => Some("檔案已被移除或改名"),
            Err(_) => Some("目前連不上這個檔案"),
        };
        let news = with(|w| {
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
            let behind = w.behind(&group);
            // The file may have been saved or replaced while we were looking.
            let Some(f) = w.files.get_mut(&tab).filter(|f| (f.token, f.was) == (token, was) && f.path == path) else { return false };
            if !away {
                f.due = now + if front { FRONT } else { behind };
            }
            watchplan::news(&mut f.told, note)
        });
        if !news {
            continue;
        }
        if let Err(e) = found {
            if away || e.kind() != std::io::ErrorKind::NotFound {
                crate::diagnostics::failure(crate::diagnostics::Stage::Watch, e.raw_os_error());
            }
        }
        deliver(tab, Version::Content(token), move |a, i| {
            let buf = &mut a.tabs[i].buf;
            let note = note.or(buf.stale.then_some(CHANGED));
            if buf.stamp == Some(was) && buf.path.as_ref() == Some(&path) && buf.external != note {
                buf.external = note;
                #[cfg(feature = "bench")]
                {
                    a.stats.external_at = note.map(|_| Instant::now());
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// No other test uses this tab or this group.
    const TAB: u64 = u64::MAX - 1;
    /// A volume name that no machine has: not a drive or a share, so it is refused
    /// without any disk being asked.
    const PATH: &str = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\a.txt";
    const GROUP: &str = "volume{00000000-0000-0000-0000-000000000000}";

    #[track_caller]
    fn until(f: impl Fn(&mut Watched) -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !with(&f) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    fn told(w: &mut Watched) -> bool {
        w.files[&TAB].told.is_some()
    }

    #[test]
    fn a_new_watch_starts_over_and_a_group_thread_comes_back() {
        assert_eq!(watchplan::group(PATH), GROUP);
        let path = PathBuf::from(PATH);
        let was = Stamp { len: 0, modified: 0, id: (0, 0), identity: None, encrypted: false };
        let start = || {
            assert!(watch(TAB, 1, path.clone(), was, false));
            focus(TAB);
        };
        start();
        until(told);
        // Watched again, as after saving: the same news is news once more.
        assert!(watch(TAB, 1, path.clone(), was, false));
        assert!(!with(told));
        unwatch(TAB);
        until(|w| !w.threads.contains(GROUP));
        start();
        assert!(with(|w| w.threads.contains(GROUP)));
        until(told);
        unwatch(TAB);
        until(|w| !w.threads.contains(GROUP));
    }

    #[test]
    fn a_missing_watcher_is_reported_independently_of_the_tab_message() {
        let _one = crate::window::posted_alone();
        struct Reset(bool, u64);
        const ID: u64 = u64::MAX - 2;
        impl Drop for Reset {
            fn drop(&mut self) {
                background::FAIL.set(self.0);
                unwatch(ID);
                with(|w| {
                    if w.front == ID {
                        w.front = self.1;
                    }
                });
            }
        }
        let guard = Reset(background::FAIL.replace(true), with(|w| w.front));
        let path = PathBuf::from(r"\\?\Volume{00000000-0000-0000-0000-000000000001}\missing.txt");
        let stamp = Stamp {
            len: 0,
            modified: 0,
            id: (0, 0),
            identity: None,
            encrypted: false,
        };
        assert!(!watch(ID, 9, path, stamp, true));
        assert!(unavailable(ID, 9));
        assert!(!unavailable(ID, 8));
        focus(ID);
        assert!(unavailable(ID, 9));
        background::FAIL.set(false);
        focus(ID);
        assert!(!unavailable(ID, 9));
        drop(guard);
        assert!(!unavailable(ID, 9));
    }
}
