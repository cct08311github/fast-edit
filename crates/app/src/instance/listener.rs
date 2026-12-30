//! A pipe thread never owns the editor. File and byte limits cover all
//! queued requests, including those waiting for a confirmation or the IME.
use super::{open::Batch, replay::{self, Replay}, status::{known_name, Inventory}, ACTIONS};
use crate::app::App;
use crate::window::post;
use fast_protocol::{Action, Answer, Code, Receiver, Request};
use fastedit_core::session::MAX_TABS;
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

pub(crate) struct Listener;

#[cfg(test)]
pub(super) struct Reopen;

#[cfg(test)]
impl Drop for Reopen {
    fn drop(&mut self) {
        Listener::reopen();
    }
}

#[derive(Default)]
struct Used {
    jobs: usize,
    status: usize,
    files: usize,
    bytes: usize,
    // Accepted, but not yet handed to the window's own queue.
    posted: usize,
    closed: bool,
}

pub(super) struct Permit {
    status: bool,
    files: usize,
    bytes: usize,
}

const BYTES: usize = 8 << 20;
// Slow replies must not let queries occupy all interactive slots.
const STATUS_LIMIT: usize = 8;
// Never admit new work against poisoned accounting. Existing owners
// must still release their reservations and the window may shut down.
static USED: Mutex<Used> = Mutex::new(Used { jobs: 0, status: 0, files: 0, bytes: 0, posted: 0, closed: false });

impl Listener {
    /// A definite refusal, distinct from a full queue or a missing reply.
    pub(super) fn closing(answer: &Answer) -> bool {
        answer.code == Code::BUSY && answer.result.get("closing").is_some_and(|v| v == true)
    }

    #[cfg(test)]
    pub(crate) fn queue_usage() -> (usize, usize, usize, usize) {
        Permit::counts()
    }

    #[cfg(test)]
    pub(crate) fn fixture_device(path: &str) -> String {
        // Ask for the direct device independently of batch bookkeeping.
        super::network::Drives::default().local_device(path).expect("a direct local test drive")
    }

    #[cfg(test)]
    pub(super) fn repeat_waiting(id: &str) -> bool {
        SEEN.has_waiter(id)
    }

    /// Only the window thread may finish closing. A request that has
    /// already received TAKEN must reach that thread first.
    pub(crate) fn finish(a: &mut App) -> bool {
        let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
        if used.posted == 0 && a.requests.is_empty() && !a.front_requested {
            used.closed = true;
            return true;
        }
        drop(used);
        a.carry_on();
        a.tab_mut().buf.message = "有新的視窗要求，已暫停結束程式".into();
        false
    }

    pub(crate) fn stop() {
        USED.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
    }

    pub(crate) fn reopen() {
        USED.lock().unwrap_or_else(|e| e.into_inner()).closed = false;
    }
}

impl Permit {
    #[cfg(test)]
    fn counts() -> (usize, usize, usize, usize) {
        let used = USED.lock().unwrap();
        (used.jobs, used.files, used.bytes, used.posted)
    }

    #[cfg(test)]
    pub(super) fn assert_empty() {
        assert_eq!(Self::counts(), (0, 0, 0, 0));
        assert_eq!(USED.lock().unwrap().status, 0);
    }

    pub(super) fn for_move(request: &fast_protocol::Moved) -> Option<Self> {
        Self::take(2, request.from.path.len().checked_add(request.to.path.len())?)
    }

    pub(super) fn for_open(open: &fast_protocol::Open) -> Option<Self> {
        let names = open.files.iter().fold(0usize, |n, p| n.saturating_add(p.file.path.len()));
        Self::take(open.files.len(), names)
    }

    fn take(files: usize, bytes: usize) -> Option<Self> {
        Self::acquire(files, bytes, false)
    }

    fn status() -> Option<Self> {
        Self::acquire(0, 0, true)
    }

    fn acquire(files: usize, bytes: usize, status: bool) -> Option<Self> {
        let mut used = USED.lock().ok()?;
        if status && used.status >= STATUS_LIMIT {
            return None;
        }
        if used.closed || used.jobs >= 64 || files > MAX_TABS - used.files || bytes > BYTES - used.bytes {
            return None;
        }
        used.jobs += 1;
        used.status += usize::from(status);
        used.files += files;
        used.bytes += bytes;
        Some(Self { status, files, bytes })
    }

    /// A short drive name can expand into a long UNC path. Include both
    /// until the confirmation has been answered and the batch released.
    pub(super) fn reserve(&mut self, bytes: usize) -> Result<(), Code> {
        let mut used = USED.lock().map_err(|_| Code::BUSY)?;
        if bytes > BYTES - used.bytes {
            return Err(Code::BUSY);
        }
        used.bytes += bytes;
        self.bytes += bytes;
        Ok(())
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        let mut used = USED.lock().unwrap_or_else(|e| e.into_inner());
        used.jobs -= 1;
        used.status -= usize::from(self.status);
        used.files -= self.files;
        used.bytes -= self.bytes;
    }
}

/// Looking at the paths of a request from the pipe ends within this, inside the
/// time its sender waits.
const CHECK: Duration = Duration::from_secs(4);

static SEEN: Replay = Replay::new(replay::KEEP, replay::BYTES);

/// Does what a request asks for once, however often and by whichever way it
/// arrives. Compared is its content as `to_text` writes it, without the parts
/// that are the same for one id and without checking it a second time.
pub(super) fn once(request: Request, until: Instant, act: impl FnOnce(Action) -> Answer) -> Answer {
    let digest = serde_json::to_vec(&request.action).ok().and_then(|text| crate::memory::sha256(&text).ok());
    SEEN.run(&request.id, digest, until, || act(request.action))
}

/// Validate and reserve space before a cold start takes ownership of
/// the pipe. The same checks apply to a window that is already running.
pub(super) enum Pending {
    Show(Permit),
    Open(Batch),
}

// A queued callback owns both its ordinary reservation and this extra
// hand-off. Both must be released even if startup fails before delivery.
struct Posted;

impl Drop for Posted {
    fn drop(&mut self) {
        USED.lock().unwrap_or_else(|e| e.into_inner()).posted -= 1;
    }
}

impl Pending {
    pub(super) fn checked(action: Action, until: Instant) -> Result<Self, Code> {
        match action {
            Action::Show {} => Permit::take(0, 0).map(Self::Show).ok_or(Code::BUSY),
            Action::Open(open) => {
                let slot = Permit::for_open(&open).ok_or(Code::BUSY)?;
                Batch::checked(open, slot, until).map(Self::Open)
            }
            _ => Err(Code::ACTION),
        }
    }

    pub(super) fn enqueue(self) -> Answer {
        self.delivery().map_or_else(Answer::from, Self::submit)
    }

    fn submit(job: impl FnOnce(&mut App) + Send + 'static) -> Answer {
        // Forced shutdown or startup failure can close the queue even
        // with a hand-off outstanding. Never acknowledge a rejected job.
        if crate::window::try_post(job) { Code::TAKEN.into() } else { Code::BUSY.into() }
    }

    fn delivery(self) -> Result<impl FnOnce(&mut App), Code> {
        // Validation may have raced with shutdown. Do not post or drop
        // a permit while holding the lock that its destructor needs.
        let handoff = {
            let mut used = USED.lock().map_err(|_| Code::BUSY)?;
            if used.closed {
                return Err(Code::BUSY);
            }
            used.posted += 1;
            Posted
        };
        Ok(move |a: &mut App| {
            a.front_requested = true;
            match self {
                Self::Show(slot) => drop(slot),
                Self::Open(batch) => a.requests.push_back(batch),
            }
            drop(handoff);
        })
    }
}

impl Receiver for Listener {
    fn offers(&self, action: &str) -> bool {
        ACTIONS.contains(&action)
    }

    // Neither open nor show needs to compare the foreground window with
    // the caller. The pipe's PID is not an identity and we do not keep it.
    fn take(&self, request: Request, _caller: u32) -> Answer {
        match request.action {
            Action::Show {} | Action::Open(_) | Action::Moved(_) => {
                let until = Instant::now() + CHECK;
                once(request, until, |action| match action {
                    Action::Moved(moved) => super::movement::live(moved, until),
                    action => {
                        let mut answer = Pending::checked(action, until).map_or_else(Answer::from, Pending::enqueue);
                        // A positive refusal and a closed listener at reply
                        // time are both required to permit a new election.
                        if answer.code == Code::BUSY && USED.lock().is_ok_and(|used| used.closed) {
                            answer.result.insert("closing".into(), true.into());
                        }
                        answer
                    }
                })
            }
            Action::Status(query) => {
                let Some(slot) = Permit::status() else { return Code::BUSY.into() };
                let (send, recv) = mpsc::sync_channel(1);
                let until = Instant::now() + Duration::from_millis(750);
                post(move |a| {
                    drop(slot);
                    if Instant::now() < until && !a.quit && !a.journal.starting() {
                        let _ = send.send(a.inventory());
                    }
                });
                match recv.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(inv) => inv.answer_partial(&query.files),
                    Err(_) => Code::BUSY.into(),
                }
            }
            _ => Code::ACTION.into(),
        }
    }
}

/// A request with an id of its own.
#[cfg(test)]
pub(crate) fn request(action: Action) -> Request {
    Request { id: crate::files::unique(), action }
}

impl App {
    fn inventory(&self) -> Inventory {
        let mut inv = Inventory::default();
        for tab in &self.tabs {
            let b = &tab.buf;
            let dirty = b.needs_backup() || tab.view.pending_edits();
            if let Some(path) = &b.path {
                inv.add(known_name(path), b.stamp.and_then(|s| s.identity), dirty);
                // The original ID can still identify an alias. It cannot
                // rule out the ID of a replacement that we have not checked.
                if b.confirm_original || b.external.is_some() {
                    inv.uncertain();
                }
            }
            // Keep pending IDs unknown even when the name is unchanged.
            // While opening into a blank tab the user's input is a separate
            // draft. A reload already has its dirty entry above.
            if let Some(path) = b.wanted() {
                inv.add(known_name(path), None, false);
            }
            if let Some(path) = b.saving_to() {
                inv.add(known_name(path), None, dirty);
            }
        }
        inv
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        edit::Cmd,
        window::{posted_alone, run_posted},
    };
    use fast_protocol::{FileRef, Files, Open, Place};
    use fastedit_core::EditKind;
    use std::path::PathBuf;

    fn opened(path: &str) -> Place {
        Place { file: FileRef::new(path), line: Some(1), column: None, page: None }
    }

    #[test]
    fn nothing_is_taken_once_the_time_to_check_it_has_passed() {
        let _pipe = crate::window::posted_alone();
        let open = Action::Open(fast_protocol::Open {
            files: vec![fast_protocol::Place { file: fast_protocol::FileRef::new(r"C:\FastEdit-test\late.txt"), line: None, column: None, page: None }],
            temporary: false,
        });
        assert_eq!(Pending::checked(open, Instant::now()).err(), Some(Code::BUSY));
    }

    fn query_window(app: &mut App, query: Files) -> Answer {
        let before = crate::files::APP_DATA_LOOKUPS.get();
        let thread = std::thread::spawn(move || {
            let answer = Listener.take(request(Action::Status(query)), std::process::id());
            assert_eq!(crate::files::APP_DATA_LOOKUPS.get(), 0);
            answer
        });
        run_posted(app, |_| thread.is_finished());
        let answer = thread.join().unwrap();
        assert_eq!(crate::files::APP_DATA_LOOKUPS.get(), before);
        Permit::assert_empty();
        answer
    }

    #[test]
    fn status_is_busy_during_session_startup_and_exit() {
        let _one = posted_alone();
        let area = crate::session::tests::Area::new();
        // Hold only the fixture's lease to keep the session loader pending.
        let lease = crate::files::store::Store::at(area.0.clone()).unwrap();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        app.begin_session(Some(area.0.clone()));
        let query = || Files { files: vec![FileRef::new(r"\\offline\share\file")] };
        assert!(app.journal.starting());
        let starting = query_window(&mut app, query());
        assert!(app.journal.starting());
        drop(lease);
        run_posted(&mut app, |a| !a.journal.starting());
        assert_eq!(starting.code, Code::BUSY);
        assert_eq!(query_window(&mut app, query()).result["states"], serde_json::json!(["unknown"]));
        app.quit = true;
        assert_eq!(query_window(&mut app, query()).code, Code::BUSY);
        assert!(app.requests.is_empty() && !app.front_requested && app.tab().buf.is_blank());
    }

    #[test]
    fn status_only_uses_the_window_even_for_unavailable_paths() {
        let _one = posted_alone();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let names = [r"\\offline\share\current", r"\\offline\share", r"C:\waiting", r"C:\other"];
        app.tab_mut().buf.path = Some(PathBuf::from(names[0]));
        app.push(Cmd::Insert("test".into(), EditKind::Typing));
        app.new_tab();
        app.tab_mut().buf.pretend_opening(names[2].into(), false);
        let query = Files { files: names.into_iter().map(FileRef::new).collect() };
        let answer = query_window(&mut app, query);
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(answer.result["states"], serde_json::json!(["dirty", "dirty", "open", "unknown"]));
        assert!(app.modals.is_empty() && app.requests.is_empty());
        assert!(app.tabs[0].buf.doc.dirty() && app.tabs[1].buf.wanted().is_some());
        assert!(app.recent_files.files.is_empty());
    }

    #[test]
    fn a_live_window_cannot_exclude_files_in_independent_windows() {
        let _one = posted_alone();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let b = &mut app.tab_mut().buf;
        b.path = Some(PathBuf::from(r"C:\known"));
        b.stamp = Some(stamp(1));
        let query = Files {
            files: vec![alias(r"D:\alias", 1), alias(r"D:\other", 2)],
        };
        let answer = query_window(&mut app, query);
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(
            answer.result["states"],
            serde_json::json!(["open", "unknown"])
        );
    }

    #[test]
    fn a_pending_open_does_not_claim_an_independent_draft() {
        let _one = posted_alone();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let name = r"C:\incoming\new.txt";
        let query = [name, r"C:\incoming", r"D:\drafts\mine.txt", r"D:\drafts"].map(FileRef::new);
        a.tab_mut().buf.pretend_opening(name.into(), false);
        a.push(Cmd::Insert("separate".into(), EditKind::Typing));
        assert!(a.tab().buf.doc.dirty() && a.tab().buf.path.is_none());
        assert_eq!(a.inventory().answer(&query).result["states"], serde_json::json!(["open", "open", "unknown", "unknown"]));
        let b = &mut a.tab_mut().buf;
        b.pretend_writing(Some(query[2].path.clone().into()));
        assert_eq!(a.inventory().answer(&query).result["states"], serde_json::json!(["open", "open", "dirty", "dirty"]));
        assert!(a.tab().buf.doc.dirty() && a.modals.is_empty());
    }

    fn alias(path: &str, id: u8) -> FileRef {
        FileRef { path: path.into(), volume: Some(format!("{:016x}", 7)), file_id: Some(format!("{id:02x}").repeat(16)) }
    }

    fn stamp(id: u8) -> crate::files::Stamp {
        crate::files::Stamp { identity: Some((7, [id; 16])), id: (7, id.into()), modified: 9, len: 0, encrypted: false }
    }

    #[test]
    fn an_unrepresentable_name_is_known_only_through_its_complete_parents() {
        use std::os::windows::ffi::OsStringExt;
        let _one = posted_alone();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let root = PathBuf::from(r"C:\incoming\sub");
        let odd = std::ffi::OsString::from_wide(&[0x61, 0xd800, 0x62]);
        let path = root.join(&odd).join("file");
        a.tab_mut().buf.path = Some(path.clone());
        a.push(Cmd::Insert("separate".into(), EditKind::Typing));
        let query = [r"C:\incoming", r"C:\incoming\sub", r"C:\incoming\sub\a", r"C:\incoming\sub\a�b\file"].map(FileRef::new);
        assert_eq!(a.inventory().answer(&query).result["states"], serde_json::json!(["dirty", "dirty", "unknown", "unknown"]));
        assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
        a.tab_mut().buf.stamp = Some(stamp(1));
        let aliases = [alias(r"D:\same", 1), alias(r"D:\different", 2), alias(r"C:\incoming\sub\a�b\file", 2)];
        assert_eq!(a.inventory().answer(&aliases).result["states"], serde_json::json!(["dirty", "closed", "closed"]));
        let b = &mut a.tab_mut().buf;
        b.stamp = None;
        let path = b.path.take().unwrap();
        b.pretend_opening(path.clone(), false);
        assert_eq!(a.inventory().answer(&query).result["states"], serde_json::json!(["open", "open", "unknown", "unknown"]));
        let b = &mut a.tab_mut().buf;
        let to = b.wanted().cloned();
        b.pretend_arrived();
        b.pretend_writing(to);
        assert_eq!(a.inventory().answer(&query).result["states"], serde_json::json!(["dirty", "dirty", "unknown", "unknown"]));
        assert_eq!(a.tab().buf.saving_to(), Some(&path));
        assert!(a.tab().buf.doc.dirty() && a.modals.is_empty());
    }

    #[test]
    fn a_same_name_switch_cannot_rule_out_an_alias_before_the_reply() {
        let _one = posted_alone();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let name = r"C:\folder\open.txt";
        let query = [FileRef::new(name), alias(r"D:\old", 1), alias(r"D:\new", 2)];
        let states = |a: &App| a.inventory().answer(&query).result["states"].clone();
        let b = &mut a.tab_mut().buf;
        b.path = Some(name.into());
        b.stamp = Some(stamp(1));
        assert_eq!(states(&a), serde_json::json!(["open", "open", "closed"]));
        a.tab_mut().buf.pretend_opening(name.into(), false);
        assert_eq!(states(&a), serde_json::json!(["open", "open", "unknown"]));
        a.tab_mut().view.comp = Some((vec![0x4e2d], 0));
        assert_eq!(states(&a), serde_json::json!(["dirty", "dirty", "unknown"]));
        a.tab_mut().view.comp = None;
        a.tab_mut().buf.pretend_arrived();
        a.push(Cmd::Insert("a".into(), EditKind::Typing));
        a.tab_mut().buf.pretend_writing(Some(name.into()));
        assert_eq!(states(&a), serde_json::json!(["dirty", "dirty", "unknown"]));
        a.tab_mut().buf.pretend_idle();
        a.tab_mut().buf.confirm_original = true;
        assert_eq!(states(&a), serde_json::json!(["dirty", "dirty", "unknown"]));
        a.tab_mut().buf.confirm_original = false;
        a.tab_mut().buf.external = Some("已變更");
        assert_eq!(states(&a), serde_json::json!(["dirty", "dirty", "unknown"]));
        a.tab_mut().buf.external = None;
        a.tab_mut().buf.stamp = Some(stamp(2));
        assert_eq!(states(&a), serde_json::json!(["dirty", "closed", "dirty"]));
        assert!(a.tab().buf.doc.dirty() && a.modals.is_empty());
    }

    #[test]
    fn an_actual_replacement_can_be_queried_by_its_new_identity() {
        use crate::files::{interruption::{before_reply, fail_at, Point}, Stamp};
        use crate::session::tests::Area;
        let _one = posted_alone();
        for (lost, undo) in [(false, false), (true, false), (false, true), (true, true)] {
            let area = Area::new();
            let path = area.0.join("saved.txt");
            std::fs::write(&path, b"text").unwrap();
            let mut a = App::new(Default::default(), 96.0).unwrap();
            a.open_file(path.clone());
            run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.tab().buf.state == crate::tab::State::Ready);
            let before = a.tab().buf.stamp.unwrap().identity.unwrap();
            a.push(Cmd::Insert("new ".into(), EditKind::Typing));
            let mut write = || before_reply(|| a.save(a.id(), None, false));
            if lost {
                fail_at(Point::AfterRename, 64, write);
            } else {
                write();
            }
            assert!(a.tab().buf.writing());
            if undo {
                a.push(Cmd::Undo);
                assert!(!a.tab().buf.doc.dirty() && a.tab().buf.needs_backup());
            }
            let pending = a.inventory();
            let after = Stamp::of_path(&path).unwrap().identity.unwrap();
            assert_ne!(before, after);
            let query = [before, after].map(|(volume, id)| FileRef {
                path: r"D:\other-name".into(),
                volume: Some(format!("{volume:016x}")),
                file_id: Some(format!("{:032x}", u128::from_be_bytes(id))),
            });
            assert_eq!(pending.answer(&query).result["states"], serde_json::json!(["dirty", "unknown"]));
            let names = [FileRef::new(path.to_str().unwrap()), FileRef::new(area.0.to_str().unwrap())];
            assert_eq!(pending.answer(&names).result["states"], serde_json::json!(["dirty", "dirty"]));
            run_posted(&mut a, |a| !a.tab().buf.writing());
            let current = a.inventory().answer(&query);
            if lost {
                assert!(a.tab().buf.doc.dirty() && a.tab().buf.confirm_original);
                assert_eq!(current.result["states"], serde_json::json!(["dirty", "unknown"]));
            } else if undo {
                assert!(a.tab().buf.doc.dirty() && a.modals.is_empty());
                assert_eq!(current.result["states"], serde_json::json!(["closed", "dirty"]));
            } else {
                assert!(!a.tab().buf.doc.dirty() && a.modals.is_empty());
                assert_eq!(current.result["states"], serde_json::json!(["closed", "open"]));
            }
            assert_eq!(std::fs::read(&path).unwrap(), b"new text");
            if undo {
                let snap = a.tab().buf.doc.snapshot();
                assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Block).unwrap(), b"text");
            }
            crate::watch::unwatch(a.id());
        }
    }

    #[test]
    fn even_a_full_status_queue_leaves_room_for_interactive_requests() {
        let _one = posted_alone();
        Permit::assert_empty();
        SEEN.clear();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let slots: Vec<_> = (0..STATUS_LIMIT).map(|_| Permit::status().unwrap()).collect();
        let status = Action::Status(Files { files: vec![FileRef::new(r"C:\FastEdit-test\sample")] });
        assert_eq!(Listener.take(request(status), std::process::id()).code, Code::BUSY);
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
        run_posted(&mut app, |a| a.front_requested);
        drop(slots);
        drop(Permit::status().unwrap());
        Permit::assert_empty();
    }

    #[test]
    fn accepted_requests_hold_the_window_open_and_late_requests_are_refused() {
        let _one = posted_alone();
        Permit::assert_empty();
        SEEN.clear();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let open = || Action::Open(Open {
            files: vec![opened(r"C:\FastEdit-test\pending.txt")],
            temporary: true,
        });
        let quit = |app: &mut App| {
            app.quit_asked();
            assert!(app.may_quit());
            Listener::finish(app)
        };

        // Discarded without running, as on a startup error.
        let abandoned = Pending::checked(open(), Instant::now() + CHECK).ok().unwrap().delivery().unwrap();
        assert_eq!(Permit::counts().3, 1);
        drop(abandoned);
        Permit::assert_empty();

        // Pending in the global queue, then in the window's own queue.
        assert_eq!(Listener.take(request(open()), std::process::id()).code, Code::TAKEN);
        assert!(!quit(&mut app));
        assert!(!app.quit && app.leaving.is_none());
        run_posted(&mut app, |a| !a.requests.is_empty());
        assert!(app.front_requested);
        app.front_requested = false;
        assert!(!quit(&mut app));
        assert!(!app.quit && app.requests.len() == 1);
        drop(app.requests.pop_front());
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
        run_posted(&mut app, |a| a.front_requested);
        assert!(!quit(&mut app));
        app.front_requested = false;
        Permit::assert_empty();

        // Already validated when the user quits, not yet accepted.
        let late = Pending::checked(open(), Instant::now() + CHECK).ok().unwrap();
        let reopen = Reopen;
        assert!(quit(&mut app));
        assert_eq!(late.enqueue().code, Code::BUSY);
        assert_eq!(Listener.take(request(open()), std::process::id()).code, Code::BUSY);
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::BUSY);
        let status = Action::Status(Files { files: vec![FileRef::new(r"C:\FastEdit-test\sample")] });
        assert_eq!(Listener.take(request(status), std::process::id()).code, Code::BUSY);
        let moved = fast_protocol::Moved {
            from: FileRef::new(r"C:\FastEdit-test\old"),
            to: FileRef::new(r"C:\FastEdit-test\new"),
        };
        assert_eq!(Listener.take(request(Action::Moved(moved)), std::process::id()).code, Code::BUSY);
        let refused = request(Action::Show {});
        assert!(Listener::closing(&Listener.take(refused.clone(), std::process::id())));
        Permit::assert_empty();
        drop(reopen);
        app.carry_on();
        // Refused while closing, so the same request is taken afterwards.
        assert_eq!(Listener.take(refused, std::process::id()).code, Code::TAKEN);
        run_posted(&mut app, |a| a.front_requested);
        app.front_requested = false;
        assert_eq!(Listener.take(request(Action::Show {}), std::process::id()).code, Code::TAKEN);
        run_posted(&mut app, |a| a.front_requested);
        assert!(!app.quit && app.requests.is_empty() && app.tab().buf.is_blank());
        Permit::assert_empty();
    }

    #[test]
    fn a_request_that_comes_again_is_not_posted_again() {
        let _one = posted_alone();
        Permit::assert_empty();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let first = request(Action::Open(Open { files: vec![opened(r"C:\FastEdit-test\again.txt")], temporary: true }));
        for _ in 0..2 {
            assert_eq!(Listener.take(first.clone(), std::process::id()).code, Code::TAKEN);
        }
        let mut other = first.clone();
        other.action = Action::Show {};
        assert_eq!(Listener.take(other, std::process::id()).code, Code::MALFORMED);
        let (tx, rx) = mpsc::channel();
        post(move |_| tx.send(()).unwrap());
        run_posted(&mut app, |_| rx.try_recv().is_ok());
        assert_eq!(app.requests.len(), 1);
        drop(app);
        Permit::assert_empty();
    }

    #[test]
    fn failed_startup_disconnects_early_and_in_flight_requests() {
        // Detach is permanent in a one-window process.
        const ARGS: [&str; 4] = [
            "--exact",
            "instance::listener::tests::failed_startup_disconnects_early_and_in_flight_requests",
            "--test-threads=1",
            "--nocapture",
        ];
        const DONE: &str = "startup cleanup verified";
        if !std::env::args_os().skip(1).eq(ARGS) {
            let result = std::process::Command::new(std::env::current_exe().unwrap())
                .args(ARGS)
                .stderr(std::process::Stdio::inherit())
                .output()
                .unwrap();
            let reached = String::from_utf8_lossy(&result.stdout).contains(DONE);
            assert!(result.status.success() && reached, "child {}, completed={reached}", result.status);
            return;
        }
        let open = Action::Open(Open { files: vec![opened(r"C:\FastEdit-test\early.txt")], temporary: true });
        assert_eq!(Listener.take(request(open), std::process::id()).code, Code::TAKEN);
        let late = Pending::checked(Action::Show {}, Instant::now() + CHECK).ok().unwrap().delivery().unwrap();
        assert_eq!(Permit::counts().3, 2);
        crate::window::failed_startup();
        assert_eq!(Permit::counts(), (1, 0, 0, 1));
        assert_eq!(Pending::submit(late).code, Code::BUSY);
        Permit::assert_empty();
        println!("{DONE}");
    }

    #[test]
    fn an_expired_status_callback_releases_its_slot_without_opening_anything() {
        let _one = posted_alone();
        Permit::assert_empty();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let query = Files { files: vec![FileRef::new(r"C:\FastEdit-test\unknown")] };
        assert_eq!(Listener.take(request(Action::Status(query)), std::process::id()).code, Code::BUSY);
        assert_eq!(Permit::counts(), (1, 0, 0, 0));
        run_posted(&mut app, |_| Permit::counts().0 == 0);
        Permit::assert_empty();
        assert!(app.tab().buf.is_blank() && app.requests.is_empty() && !app.front_requested && app.modals.is_empty());
    }

    #[test]
    fn a_large_or_remote_batch_must_wait_for_confirmation_before_any_open() {
        let _one = posted_alone();
        for files in [vec![opened(r"C:\item.txt"); 101], vec![opened(r"\\offline\share\item.txt")]] {
            let mut app = App::new(Default::default(), 96.0).unwrap();
            let answer = Listener.take(request(Action::Open(Open { files, temporary: true })), std::process::id());
            assert_eq!(answer.code, Code::TAKEN);
            run_posted(&mut app, |a| !a.requests.is_empty());
            assert!(app.front_requested);
            assert!(!app.open_requests(Some(Duration::ZERO)));
            assert!(app.modals.is_empty() && app.requests.len() == 1);
            assert!(!app.open_requests(Some(fastedit_core::timing::QUIET)));
            assert!(app.modals.front().unwrap().background);
            assert!(matches!(app.modals.front().map(|m| &m.ask), Some(crate::app::Ask::Requested(..))));
            assert!(app.requests.is_empty() && app.tabs.len() == 1 && app.tab().buf.is_blank());
        }
    }

    #[test]
    fn a_path_through_a_junction_is_opened_where_it_leads() {
        let _one = posted_alone();
        // Drop the test window (and its watches) before the area, also on panic.
        let area = crate::session::tests::Area::new();
        let dir = area.0.clone();
        let (real, link) = (dir.join("real"), dir.join("link"));
        std::fs::create_dir(&real).unwrap();
        std::fs::write(real.join("file.txt"), b"sample").unwrap();
        crate::files::tests::junction(&link, &real);
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let files = vec![opened(link.join("file.txt").to_str().unwrap())];
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: false })), std::process::id()).code, Code::TAKEN);
        run_posted(&mut a, |a| !a.requests.is_empty());
        assert!(!a.open_requests(None));
        assert!(a.modals.is_empty());
        run_posted(&mut a, |a| a.tab().buf.state == crate::tab::State::Ready && a.tab().buf.path.is_some());
        assert_eq!(a.tab().buf.path.as_deref(), Some(real.join("file.txt").as_path()));
        assert!(a.tab().buf.local_only);
        let (tab, token) = (a.id(), a.tab().buf.token);
        assert!(crate::watch::registered(tab, token, &real.join("file.txt")));
        drop(a);
        assert!(!crate::watch::registered(tab, token, &real.join("file.txt")));
        std::fs::remove_dir(&link).unwrap();
        drop(area);
        assert!(!dir.try_exists().unwrap());
    }

    #[test]
    fn a_disk_that_cannot_be_told_is_asked_about_not_refused() {
        let _one = posted_alone();
        // Only consult the local device table. Probing a drive root
        // can connect to a share before the question has been asked.
        let mut drives = crate::instance::network::Drives::default();
        let path = (b'D'..=b'Z')
            .rev()
            .map(|l| format!(r"{}:\file.txt", char::from(l)))
            .find(|path| drives.mapping(path).is_none())
            .expect("a drive without a verifiable mapping");
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let files = vec![opened(&path)];
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: false })), std::process::id()).code, Code::TAKEN);
        run_posted(&mut a, |a| !a.requests.is_empty());
        assert!(!a.open_requests(None));
        let crate::app::Ask::Requested(batch, text) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(text.contains("無法判斷磁碟的種類") && text.contains(&path));
        assert!(a.tab().buf.is_blank());

        // Even a yes cannot confirm a mapping we never observed.
        a.requests.push_front(batch);
        assert!(!a.open_requests(None));
        let crate::app::Ask::Error(text) = a.modals.pop_front().unwrap().ask else { panic!() };
        assert!(text.contains(&path) && text.contains("無法確認"));
        assert!(a.requests.is_empty() && a.tabs.len() == 1 && a.tab().buf.is_blank());
        assert!(a.tab().buf.wanted().is_none() && a.recent_files.files.is_empty());
        Permit::assert_empty();
    }

    #[test]
    fn every_server_is_shown_before_the_first_open() {
        let _one = posted_alone();
        let area = crate::session::tests::Area::new();
        let local = area.entry(1).path.unwrap();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let files = std::iter::once(opened(&local))
            .chain((0..9).map(|n| opened(&format!(r"\\host{n}\share\file"))))
            .collect();
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: false })), std::process::id()).code, Code::TAKEN);
        run_posted(&mut a, |a| !a.requests.is_empty());
        for n in [0, 8] {
            assert!(!a.open_requests(None));
            let m = a.modals.pop_front().unwrap();
            let crate::app::Ask::Requested(batch, text) = m.ask else { panic!() };
            assert!(text.contains(&format!("host{n}")));
            assert_eq!(a.tabs.len(), 1);
            assert!(a.tab().buf.is_blank());
            assert!(a.tab().buf.wanted().is_none() && a.recent_files.files.is_empty());
            if n == 0 {
                a.requests.push_front(batch);
            }
        }
        // The window drops a declined batch. Even the first local item
        // stays unopened and a new, independent request can be admitted.
        assert!(a.requests.is_empty() && a.modals.is_empty());
        Permit::assert_empty();
        let files = vec![opened(&local)];
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: false })), std::process::id()).code, Code::TAKEN);
        run_posted(&mut a, |a| !a.requests.is_empty());
        assert!(!a.open_requests(None));
        run_posted(&mut a, |a| a.tab().buf.state == crate::tab::State::Ready && a.tab().buf.path.is_some());
        assert_eq!(a.tab().buf.path.as_deref(), Some(std::path::Path::new(&local)));
        assert!(a.requests.is_empty() && a.modals.is_empty() && a.recent_files.files.len() == 1);
        Permit::assert_empty();
    }

    #[test]
    fn a_confirmed_drive_request_keeps_its_unc_path_for_later_reads() {
        use std::env::{var, VarError};
        let (drive, share) = (var("FASTEDIT_TEST_DRIVE"), var("FASTEDIT_TEST_SHARE"));
        if matches!((&drive, &share), (Err(VarError::NotPresent), Err(VarError::NotPresent))) {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "loopback SMB fixture required in CI");
            eprintln!("SMB fixture not configured. Run tools/test-with-share.ps1 on Windows.");
            return;
        }
        let _one = posted_alone();
        let (drive, share) = (drive.unwrap(), share.unwrap());
        assert!(share.starts_with(r"\\localhost\fastedit-test-"));
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let leaf = format!("Mapped-{}.txt", crate::files::unique());
        let direct = format!(r"{share}\{leaf}");
        let file = format!("{drive}{leaf}");
        let files = vec![opened(&file)];
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: false })), std::process::id()).code, Code::TAKEN);
        run_posted(&mut app, |a| !a.requests.is_empty());
        assert!(!app.open_requests(None));
        let crate::app::Ask::Requested(batch, prompt) = app.modals.pop_front().unwrap().ask else { panic!() };
        assert!(prompt.contains("localhost") && prompt.contains("UNC"));
        assert!(app.tab().buf.is_blank() && app.requests.is_empty());

        // Create the synthetic file only after the consent question.
        use std::io::Write;
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_WRITE};
        // Clean up by the original handle, even on a failed assertion.
        // Never remove the path a second file might have taken over.
        struct Sample(std::fs::File, u64);
        impl Drop for Sample {
            fn drop(&mut self) {
                crate::watch::unwatch(self.1);
                let removed = crate::files::delete(&self.0);
                if !std::thread::panicking() {
                    removed.unwrap();
                }
            }
        }
        let created = std::fs::OpenOptions::new().write(true).create_new(true)
            .access_mode((FILE_GENERIC_WRITE | DELETE).0).open(&direct).unwrap();
        let mut sample = Sample(created, app.id());
        sample.0.write_all(b"sample").unwrap();
        sample.0.sync_all().unwrap();
        app.requests.push_front(batch);
        assert!(!app.open_requests(None));
        sample.1 = app.id();
        let request = app.tab().session_entry().unwrap().unwrap();
        assert!(request.path.unwrap().eq_ignore_ascii_case(&direct));
        run_posted(&mut app, |a| a.tab().buf.state == crate::tab::State::Ready && a.tab().buf.path.is_some());
        let loaded = app.tab().session_entry().unwrap().unwrap();
        assert!(loaded.path.unwrap().eq_ignore_ascii_case(&direct));
        assert_eq!(app.tab().buf.doc.snapshot().read(0, 6, fastedit_core::Access::Cached).unwrap(), b"sample");
        drop(sample);
    }

    #[test]
    fn the_queue_is_bounded_even_before_the_window_is_ready() {
        let _one = posted_alone();
        let files = vec![opened(&"a".repeat(BYTES / 2)), opened(&"b".repeat(BYTES / 2 + 1))];
        assert_eq!(Listener.take(request(Action::Open(Open { files, temporary: true })), std::process::id()).code, Code::BUSY);
        Permit::assert_empty();
        let mut last = Permit::take(1, BYTES - 1).unwrap();
        assert_eq!(last.reserve(2), Err(Code::BUSY));
        assert!(last.reserve(1).is_ok());
        assert_eq!(last.reserve(1), Err(Code::BUSY));
        drop(last);
        let full = Permit::take(MAX_TABS, 8 << 20).unwrap();
        assert!(Permit::take(1, 0).is_none());
        assert!(Permit::take(0, 1).is_none());
        drop(full);
        let slots: Vec<_> = (0..64).map(|_| Permit::take(0, 0).unwrap()).collect();
        let saturated = Listener.take(request(Action::Show {}), std::process::id());
        assert_eq!(saturated.code, Code::BUSY);
        assert!(!Listener::closing(&saturated));
        let moved = || fast_protocol::Moved {
            from: FileRef::new(r"C:\before"),
            to: FileRef::new(r"C:\after"),
        };
        assert_eq!(Listener.take(request(Action::Moved(moved())), std::process::id()).code, Code::BUSY);
        assert_eq!(Permit::counts(), (64, 0, 0, 0));
        drop(slots);
        let names = Permit::take(0, BYTES - 1).unwrap();
        assert_eq!(Listener.take(request(Action::Moved(moved())), std::process::id()).code, Code::BUSY);
        drop(names);
        Permit::assert_empty();
        assert!(Permit::take(1, 1).is_some());
    }
}
