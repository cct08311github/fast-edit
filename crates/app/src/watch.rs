//! Notices when another program changes, cuts or replaces an open file. Every drive or
//! share has a thread of its own, so that a server that does not answer holds up only
//! its own files, and never more than that one thread.
use crate::app::deliver;
use crate::background;
use crate::files::Stamp;
use crate::tab::Version;
use fastedit_core::watchplan::{self, FRONT, GAP};
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

#[derive(Clone)]
struct Probe {
    token: u64,
    path: PathBuf,
    was: Stamp,
    local_only: bool,
    group: String,
}
struct File {
    // A registration can be replaced even with the same path, token and stamp.
    probe: Arc<Probe>,
    due: Instant,
    /// Last queued observation. A lost reply sets refresh for the next probe.
    told: Option<&'static str>,
    /// A previous watch may have left a warning on the tab.
    refresh: bool,
    /// A peer could not reach the volume. Its own check is postponed.
    delayed: bool,
}
#[derive(Default)]
struct Watched {
    /// By tab.
    files: HashMap<u64, File>,
    /// Groups that have a thread, whether it is waiting or stuck.
    threads: HashSet<String>,
    /// A blocked call delays even new registrations in the same group.
    probing: HashMap<String, Instant>,
    front: u64,
}
static WATCHED: Mutex<Option<Watched>> = Mutex::new(None);
static WAKE: Condvar = Condvar::new();

fn with<R>(f: impl FnOnce(&mut Watched) -> R) -> R {
    f(WATCHED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default))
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
        watchplan::behind(self.files.values().filter(|f| f.probe.group == group).count())
    }

    fn register(&mut self, tab: u64, probe: Arc<Probe>, now: Instant) {
        let due = now + if self.front == tab { FRONT } else { self.behind(&probe.group) };
        let refresh = self.files.contains_key(&tab);
        self.files.insert(tab, File { probe, due, told: None, refresh, delayed: false });
    }

    fn unavailable(&self, tab: u64, token: u64) -> bool {
        self.unavailable_at(tab, token, Instant::now())
    }

    fn unavailable_at(&self, tab: u64, token: u64, now: Instant) -> bool {
        self.files.get(&tab).is_some_and(|f| {
            let group = &f.probe.group;
            f.probe.token == token && (f.delayed || !self.threads.contains(group)
                || self.probing.get(group).is_some_and(|start| now.saturating_duration_since(*start) >= watchplan::LONGEST))
        })
    }

    fn current(&self, tab: u64, probe: &Arc<Probe>) -> bool {
        self.files.get(&tab).is_some_and(|f| Arc::ptr_eq(&f.probe, probe))
    }

    /// Some(None) explicitly clears a previous warning. None leaves the tab alone.
    fn report(
        &mut self,
        tab: u64,
        probe: &Arc<Probe>,
        found: &std::io::Result<Stamp>,
        wait: &mut Duration,
        now: Instant,
    ) -> Option<Option<&'static str>> {
        // A late result must not even reschedule this group.
        if !self.current(tab, probe) {
            return None;
        }
        let away = found.as_ref().is_err_and(offline);
        let note = match found {
            Ok(now) if *now == probe.was => None,
            Ok(now) if now.id != probe.was.id => Some("檔案已被換成另一個新檔"),
            Ok(now) if now.len > probe.was.len => Some("檔案有新增內容"),
            Ok(now) if now.len < probe.was.len => Some("檔案已被截短"),
            Ok(_) => Some(CHANGED),
            Err(e) if !away && e.kind() == std::io::ErrorKind::NotFound => Some("檔案已被移除或改名"),
            Err(_) => Some("目前連不上這個檔案"),
        };
        let back = *wait > FRONT;
        *wait = if away { watchplan::longer(*wait) } else { FRONT };
        if away || back {
            // One attempt speaks for the whole group, both ways.
            for f in self.files.values_mut().filter(|f| f.probe.group == probe.group) {
                f.due = if away { now + *wait } else { now };
                // Keep the specific last result for each file. Only the
                // status bar reports that its next check has been delayed.
                f.delayed |= away;
            }
        }
        let delay = if self.front == tab { FRONT } else { self.behind(&probe.group) };
        let f = self.files.get_mut(&tab)?;
        if !away {
            f.due = now + delay;
        }
        let delayed = std::mem::replace(&mut f.delayed, false);
        let refresh = std::mem::take(&mut f.refresh) || (delayed && !away);
        (watchplan::news(&mut f.told, note) || refresh).then_some(note)
    }
}

pub const CHANGED: &str = "檔案已被其他程式修改";

/// False if the file cannot be watched for now.
pub fn watch(tab: u64, token: u64, path: PathBuf, was: Stamp, local_only: bool) -> bool {
    let group = watchplan::group(&path.to_string_lossy());
    let ok = with(|w| {
        w.register(tab, Arc::new(Probe { token, path, was, local_only, group: group.clone() }), Instant::now());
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
    with(|w| w.unavailable(tab, token))
}

pub fn unwatch(tab: u64) {
    with(|w| w.files.remove(&tab));
    WAKE.notify_all();
}

/// A stronger protection requirement keeps the same file and token.
/// Invalidate outstanding replies and recheck even unchanged observations.
pub(crate) fn restamp(tab: u64, token: u64, path: &Path, old: Stamp, new: Stamp) {
    with(|w| {
        let Some(f) = w.files.get_mut(&tab) else { return };
        if f.probe.token == token && f.probe.path.as_os_str() == path.as_os_str() && f.probe.was == old && old != new {
            Arc::make_mut(&mut f.probe).was = new;
            f.refresh = true;
        }
    });
}

#[cfg(test)]
pub(crate) fn registered(tab: u64, content: u64, path: &std::path::Path) -> bool {
    with(|w| w.files.get(&tab).is_some_and(|f| content == f.probe.token && f.probe.path == path))
}

/// The tab now on screen is looked at without waiting for its turn.
pub fn focus(tab: u64) {
    with(|w| {
        w.front = tab;
        if let Some(f) = w.files.get_mut(&tab) {
            f.due = Instant::now();
            // Tried again if no thread could be had before.
            let group = f.probe.group.clone();
            w.start(&group);
        }
    });
    WAKE.notify_all();
}

/// Sleeps until a file of this group is due. `None` when the group has none left.
/// `last` is when a tab behind was last looked at, which sets their pace.
fn next(group: &str, last: &mut Instant) -> Option<(u64, Arc<Probe>)> {
    let mut lock: MutexGuard<Option<Watched>> = WATCHED.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let w = lock.get_or_insert_with(Default::default);
        let front = w.front;
        let now = Instant::now();
        let paced = *last + GAP;
        // The one on screen does not wait for the pace, and goes first of those due.
        let when = |tab: u64, f: &File| if tab == front { f.due } else { f.due.max(paced) };
        let soonest = w.files.iter().filter(|f| f.1.probe.group == group).min_by_key(|(&tab, f)| (when(tab, f).max(now), tab != front, f.due));
        let Some((&tab, f)) = soonest else {
            w.threads.remove(group);
            return None;
        };
        let at = when(tab, f);
        if at <= now {
            if tab != front {
                *last = now;
            }
            let probe = f.probe.clone();
            w.probing.insert(group.to_owned(), now);
            return Some((tab, probe));
        }
        lock = WAKE.wait_timeout(lock, at - now).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// ERROR_PATH_NOT_FOUND on a disconnected drive is not proof of deletion.
/// Only a worker may confirm the root. Keep the native cause for diagnostics.
pub(crate) fn check_absence(path: &Path, local_only: bool, error: io::Error) -> io::Error {
    if error.raw_os_error() == Some(3) && crate::files::root_available(path, local_only) {
        io::Error::new(io::ErrorKind::NotFound, error)
    } else {
        error
    }
}

pub(crate) fn error_code(error: &io::Error) -> Option<i32> {
    error.raw_os_error().or_else(|| error.get_ref()?.downcast_ref::<io::Error>()?.raw_os_error())
}

pub(crate) fn offline(error: &io::Error) -> bool {
    error.raw_os_error().is_some_and(|code| code == 3 || watchplan::unreachable(code))
}

/// A post can be dropped by the window or rejected by the tab's version
/// check. Retry the latest observation at the normal pace of this drive.
struct Notice {
    tab: u64,
    pending: Option<Arc<Probe>>,
}

impl Notice {
    fn apply(mut self, a: &mut crate::app::App, i: usize, note: Option<&'static str>) {
        let Some(probe) = &self.pending else { return };
        if !with(|w| w.current(self.tab, probe)) {
            return;
        }
        let buf = &mut a.tabs[i].buf;
        if buf.stamp != Some(probe.was) || buf.path.as_ref() != Some(&probe.path) {
            return;
        }
        let note = note.or(buf.stale.then_some(CHANGED));
        if buf.external != note {
            buf.external = note;
            #[cfg(feature = "bench")]
            {
                a.stats.external_at = note.map(|_| Instant::now());
            }
        }
        self.pending = None;
    }
}

impl Drop for Notice {
    fn drop(&mut self) {
        let Some(probe) = &self.pending else { return };
        with(|w| {
            if let Some(f) = w.files.get_mut(&self.tab).filter(|f| Arc::ptr_eq(&f.probe, probe)) {
                f.refresh = true;
            }
        });
    }
}

struct Watching<'a>(&'a str);

impl Drop for Watching<'_> {
    fn drop(&mut self) {
        // Normal retirement is atomic in next(). A new worker may already
        // own this group by the time the previous one returns.
        if std::thread::panicking() {
            with(|w| {
                w.probing.remove(self.0);
                w.threads.remove(self.0);
                for f in w.files.values_mut().filter(|f| f.probe.group == self.0) {
                    f.refresh = true;
                }
            });
        }
    }
}

fn run(group: String) {
    let _watching = Watching(&group);
    // Longer than usual while the drive or server does not answer.
    let mut wait = FRONT;
    let mut last = Instant::now();
    while let Some((tab, probe)) = next(&group, &mut last) {
        let found = Stamp::probe(&probe.path, probe.local_only)
            .map_err(|e| check_absence(&probe.path, probe.local_only, e));
        let Some(note) = with(|w| {
            w.probing.remove(&group);
            w.report(tab, &probe, &found, &mut wait, Instant::now())
        }) else {
            continue;
        };
        if let Err(e) = found {
            if offline(&e) || e.kind() != io::ErrorKind::NotFound {
                crate::diagnostics::failure(crate::diagnostics::Stage::Watch, error_code(&e));
            }
        }
        let version = Version::Content(probe.token);
        let notice = Notice { tab, pending: Some(probe) };
        deliver(tab, version, move |a, i| notice.apply(a, i, note));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Probe {
        Probe {
            token: 42,
            path: PathBuf::from("D:/sample"),
            was: Stamp { len: 5, modified: 1, id: (1, 2), identity: None, encrypted: false },
            local_only: true,
            group: "d:".into(),
        }
    }

    #[test]
    fn the_same_file_can_grow_shrink_change_be_replaced_or_disappear() {
        let mut files = Watched::default();
        let mut wait = FRONT;
        let now = Instant::now();
        let probe = Arc::new(sample());
        files.register(1, probe.clone(), now);
        let was = probe.was;
        for (found, note) in [
            (Ok(was), None),
            (Ok(Stamp { len: 6, ..was }), Some(Some("檔案有新增內容"))),
            (Ok(Stamp { len: 1, ..was }), Some(Some("檔案已被截短"))),
            (Ok(Stamp { modified: 2, ..was }), Some(Some(CHANGED))),
            (Ok(Stamp { id: (2, 3), len: 8, ..was }), Some(Some("檔案已被換成另一個新檔"))),
            (Err(std::io::ErrorKind::NotFound.into()), Some(Some("檔案已被移除或改名"))),
            (Ok(was), Some(None)),
        ] {
            assert_eq!(files.report(1, &probe, &found, &mut wait, now), note);
            assert_eq!(files.report(1, &probe, &found, &mut wait, now), None);
            assert_eq!(wait, FRONT);
        }
    }

    #[test]
    fn unverified_missing_path_does_not_announce_file_removal() {
        let mut files = Watched::default();
        let now = Instant::now();
        let probe = Arc::new(sample());
        files.register(1, probe.clone(), now);
        let mut wait = FRONT;
        let lost = Err(std::io::Error::from_raw_os_error(3));
        assert_eq!(files.report(1, &probe, &lost, &mut wait, now), Some(Some("目前連不上這個檔案")));
        assert!(wait > FRONT);
        let denied = std::io::Error::from_raw_os_error(5);
        let checked = check_absence(&probe.path, true, denied);
        assert_eq!(checked.raw_os_error(), Some(5));
    }

    #[test]
    fn temporary_loss_and_return_of_a_drive_reschedules_only_its_group() {
        let mut files = Watched { front: 1, ..Default::default() };
        let mut wait = FRONT;
        let now = Instant::now();
        let probe = Arc::new(sample());
        files.register(1, probe.clone(), now);
        files.register(2, Arc::new(sample()), now);
        files.register(3, Arc::new(Probe { group: "z:".into(), ..sample() }), now);
        let other = files.files[&3].due;
        for n in [1, 3] { files.threads.insert(files.files[&n].probe.group.clone()); }
        let peer = files.files[&2].probe.clone();
        files.files.get_mut(&2).unwrap().told = Some(CHANGED);
        assert!(!files.unavailable(2, peer.token));
        let offline = Err(std::io::Error::from_raw_os_error(53));
        for (i, secs) in [2, 4, 8, 16, 30, 30].into_iter().enumerate() {
            let reply = files.report(1, &probe, &offline, &mut wait, now);
            assert_eq!(reply, (i == 0).then_some(Some("目前連不上這個檔案")));
            assert_eq!(wait, Duration::from_secs(secs));
            assert_eq!(files.files[&1].due, now + wait);
            assert_eq!(files.files[&2].due, now + wait);
            assert_eq!(files.files[&3].due, other);
            assert!(files.unavailable(2, peer.token));
            assert!(!files.unavailable(2, peer.token.wrapping_add(1)));
            assert!(!files.unavailable(3, files.files[&3].probe.token));
            assert_eq!(files.files[&2].told, Some(CHANGED));
        }
        assert_eq!(files.report(1, &probe, &Ok(probe.was), &mut wait, now), Some(None));
        assert_eq!(wait, FRONT);
        assert_eq!(files.files[&1].due, now + FRONT);
        assert_eq!(files.files[&2].due, now);
        assert_eq!(files.files[&3].due, other);
        // A different file succeeding cannot certify this one.
        assert!(files.unavailable(2, peer.token));
        assert_eq!(files.report(2, &peer, &Ok(peer.was), &mut wait, now), Some(None));
        assert!(!files.unavailable(2, peer.token));
    }

    #[test]
    fn a_stalled_probe_delays_only_its_group_before_the_call_returns() {
        let mut w = Watched::default();
        let now = Instant::now();
        for id in 1..=2 {
            w.register(id, Arc::new(sample()), now);
        }
        w.register(3, Arc::new(Probe { group: "e:".into(), ..sample() }), now);
        w.threads.extend(["d:".to_owned(), "e:".to_owned()]);
        w.probing.insert("d:".into(), now);
        let deadline = now + watchplan::LONGEST;
        assert!(!w.unavailable_at(1, 42, deadline - FRONT));
        assert!(w.unavailable_at(1, 42, deadline));
        assert!(w.unavailable_at(2, 42, deadline));
        assert!(!w.unavailable_at(2, 43, deadline));
        assert!(!w.unavailable_at(3, 42, deadline));
        w.probing.remove("d:");
        assert!(!w.unavailable_at(1, 42, deadline));
    }

    #[test]
    fn probe_replies_reach_the_tab_after_an_encryption_upgrade_and_keep_stale_notices() {
        use crate::window::{posted_alone, run_posted};
        use windows::Win32::Foundation::HWND;
        let _one = posted_alone();
        let area = crate::session::tests::Area::new();
        let path = area.0.join("watch.txt");
        std::fs::write(&path, b"sample").unwrap();
        let mut a = crate::app::App::new(HWND::default(), 96.0).unwrap();
        let id = a.id();
        let b = &mut a.tab_mut().buf;
        let token = b.token;
        let disk = Stamp::probe(&path, false).unwrap();
        let plain = Stamp { encrypted: false, ..disk };
        b.path = Some(path.clone());
        b.stamp = Some(plain);
        assert!(watch(id, token, path.clone(), plain, false));
        let previous = with(|w| w.files[&id].probe.clone());
        b.observed_encryption(id, token, Some(&path), Some(plain));
        assert!(!with(|w| w.current(id, &previous)));
        assert_eq!(with(|w| w.files[&id].probe.was), b.stamp.unwrap());
        std::fs::write(&path, b"sample grows").unwrap();
        focus(id);
        run_posted(&mut a, |a| a.tab().buf.external == Some("檔案有新增內容"));
        let current = Stamp::probe(&path, false).unwrap();
        let b = &mut a.tab_mut().buf;
        b.stamp = Some(current);
        b.stale = true;
        assert!(watch(id, token, path.clone(), current, false));
        focus(id);
        run_posted(&mut a, |a| a.tab().buf.external == Some(CHANGED));
        a.tab_mut().buf.stale = false;
        assert!(watch(id, token, path, current, false));
        focus(id);
        run_posted(&mut a, |a| a.tab().buf.external.is_none());
        unwatch(id);
    }

    #[test]
    fn a_dropped_notice_repeats_only_for_the_registration_that_sent_it() {
        const ID: u64 = u64::MAX - 501;
        let probe = Arc::new(Probe { group: "notice-test".into(), ..sample() });
        let now = Instant::now();
        let changed = Ok(Stamp { modified: 2, ..probe.was });
        let mut wait = FRONT;
        with(|w| w.register(ID, probe.clone(), now));
        let report = |wait: &mut Duration| with(|w| w.report(ID, &probe, &changed, wait, now));
        assert_eq!(report(&mut wait), Some(Some(CHANGED)));
        assert_eq!(report(&mut wait), None);
        drop(Notice { tab: ID, pending: Some(probe.clone()) });
        assert_eq!(report(&mut wait), Some(Some(CHANGED)));
        let stale = Notice { tab: ID, pending: Some(probe.clone()) };
        let new = Arc::new((*probe).clone());
        with(|w| w.register(ID, new.clone(), now));
        let mut fresh = || with(|w| w.report(ID, &new, &Ok(new.was), &mut wait, now));
        assert_eq!(fresh(), Some(None));
        drop(stale);
        assert_eq!(fresh(), None);
        drop(Notice { tab: ID, pending: Some(new.clone()) });
        assert_eq!(fresh(), Some(None));
        unwatch(ID);
    }

    #[test]
    #[cfg(panic = "unwind")]
    fn an_interrupted_watcher_releases_its_slot_and_invalidates_prior_notices() {
        const ID: u64 = u64::MAX - 502;
        let group = "watch-unwind-test";
        let probe = Arc::new(Probe { group: group.into(), ..sample() });
        let now = Instant::now();
        with(|w| {
            w.register(ID, probe.clone(), now);
            w.threads.insert(group.into());
            w.probing.insert(group.into(), now);
        });
        assert!(std::panic::catch_unwind(|| {
            let _watching = Watching(group);
            panic!("stop this worker");
        }).is_err());
        assert!(unavailable(ID, probe.token));
        assert!(with(|w| !w.probing.contains_key(group) && w.files[&ID].refresh));
        unwatch(ID);
    }

    #[test]
    fn watching_again_clears_a_warning_even_if_the_same_path_and_stamp_are_reused() {
        let mut files = Watched::default();
        let mut wait = FRONT;
        let now = Instant::now();
        let old = Arc::new(sample());
        files.register(1, old.clone(), now);
        files.register(2, Arc::new(sample()), now);
        let peer = files.files[&2].due;
        let changed = Ok(Stamp { modified: 2, ..old.was });
        assert_eq!(files.report(1, &old, &changed, &mut wait, now), Some(Some(CHANGED)));
        let new = Arc::new(sample());
        files.register(1, new.clone(), now);
        assert!(!files.current(1, &old));
        let lost = Err(std::io::Error::from_raw_os_error(53));
        assert_eq!(files.report(1, &old, &lost, &mut wait, now), None);
        assert_eq!(wait, FRONT);
        assert_eq!(files.files[&2].due, peer);
        assert_eq!(files.report(1, &new, &Ok(new.was), &mut wait, now), Some(None));
        assert_eq!(files.report(1, &new, &Ok(new.was), &mut wait, now), None);
        files.register(1, Arc::new(Probe { token: 43, ..sample() }), now);
        assert_eq!(files.report(1, &new, &changed, &mut wait, now), None);
    }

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
