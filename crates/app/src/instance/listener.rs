//! A pipe thread never owns the editor. File and byte limits cover all
//! queued requests, including those waiting for a confirmation or the IME.
use super::{open::Batch, status::Inventory, ACTIONS};
use crate::app::App;
use crate::window::post;
use fast_protocol::{Action, Answer, Code, Receiver};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

pub(crate) struct Listener;

#[derive(Default)]
struct Used {
    jobs: usize,
    files: usize,
    bytes: usize,
}

pub(super) struct Permit {
    files: usize,
    bytes: usize,
}

const BYTES: usize = 8 << 20;
static USED: Mutex<Used> = Mutex::new(Used { jobs: 0, files: 0, bytes: 0 });

impl Permit {
    #[cfg(test)]
    fn counts() -> (usize, usize, usize) {
        let used = USED.lock().unwrap();
        (used.jobs, used.files, used.bytes)
    }

    #[cfg(test)]
    pub(super) fn assert_empty() {
        assert_eq!(Self::counts(), (0, 0, 0));
    }

    fn take(files: usize, bytes: usize) -> Option<Self> {
        let mut used = USED.lock().ok()?;
        if used.jobs >= 64 || files > 12_000 - used.files || bytes > BYTES - used.bytes {
            return None;
        }
        used.jobs += 1;
        used.files += files;
        used.bytes += bytes;
        Some(Self { files, bytes })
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
        used.files -= self.files;
        used.bytes -= self.bytes;
    }
}

/// Validate and reserve space before a cold start takes ownership of
/// the pipe. The same checks apply to a window that is already running.
pub(super) enum Pending {
    Show(Permit),
    Open(Batch),
}

impl Pending {
    pub(super) fn checked(action: Action) -> Result<Self, Code> {
        match action {
            Action::Show {} => Permit::take(0, 0).map(Self::Show).ok_or(Code::BUSY),
            Action::Open(open) => {
                let names = open.files.iter().fold(0usize, |n, p| n.saturating_add(p.file.path.len()));
                let slot = Permit::take(open.files.len(), names).ok_or(Code::BUSY)?;
                Batch::checked(open, slot).map(Self::Open)
            }
            _ => Err(Code::ACTION),
        }
    }

    pub(super) fn enqueue(self) -> Answer {
        post(move |a| {
            a.front_requested = true;
            match self {
                Self::Show(slot) => drop(slot),
                Self::Open(batch) => a.requests.push_back(batch),
            }
        });
        Code::TAKEN.into()
    }
}

impl Receiver for Listener {
    fn offers(&self, action: &str) -> bool {
        ACTIONS.contains(&action)
    }

    fn take(&self, action: Action) -> Answer {
        match action {
            Action::Show {} | Action::Open(_) => Pending::checked(action).map_or_else(Answer::from, Pending::enqueue),
            Action::Moved(request) => super::movement::live(request),
            Action::Status(query) => {
                let Some(slot) = Permit::take(0, 0) else { return Code::BUSY.into() };
                let (send, recv) = mpsc::sync_channel(1);
                let until = Instant::now() + Duration::from_millis(750);
                post(move |a| {
                    drop(slot);
                    if Instant::now() < until && !a.quit && !a.journal.starting() {
                        let _ = send.send(a.inventory());
                    }
                });
                match recv.recv_timeout(until.saturating_duration_since(Instant::now())) {
                    Ok(inv) => inv.answer(&query.files),
                    Err(_) => Code::BUSY.into(),
                }
            }
            _ => Code::ACTION.into(),
        }
    }
}

impl App {
    fn inventory(&self) -> Inventory {
        let mut inv = Inventory::default();
        for tab in &self.tabs {
            let b = &tab.buf;
            let dirty = b.doc.dirty() || tab.view.pending_edits();
            if let Some(path) = &b.path {
                inv.add(path.to_str(), b.stamp.and_then(|s| s.identity), dirty);
            }
            for path in [&b.wanted, &b.saving_to].into_iter().flatten() {
                if Some(path) != b.path.as_ref() {
                    inv.add(path.to_str(), None, dirty);
                }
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
    fn status_only_uses_the_window_even_for_unavailable_paths() {
        let _one = posted_alone();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let names = [r"\\offline\share\current", r"\\offline\share", r"C:\waiting", r"C:\other"];
        app.tab_mut().buf.path = Some(PathBuf::from(names[0]));
        app.push(Cmd::Insert("test".into(), EditKind::Typing));
        app.new_tab();
        app.tab_mut().buf.wanted = Some(names[2].into());
        let query = Files { files: names.into_iter().map(FileRef::new).collect() };
        let thread = std::thread::spawn(move || Listener.take(Action::Status(query)));
        // Process the posted call without waiting for the worker to
        // finish serializing its answer.
        run_posted(&mut app, |_| thread.is_finished());
        let answer = thread.join().unwrap();
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(answer.result["states"], serde_json::json!(["dirty", "dirty", "open", "unknown"]));
        assert!(app.modals.is_empty() && app.requests.is_empty());
        assert!(app.tabs[0].buf.doc.dirty() && app.tabs[1].buf.wanted.is_some());
        assert!(app.recent_files.files.is_empty());
    }

    #[test]
    fn an_expired_status_callback_releases_its_slot_without_opening_anything() {
        let _one = posted_alone();
        Permit::assert_empty();
        let mut app = App::new(Default::default(), 96.0).unwrap();
        let query = Files { files: vec![FileRef::new(r"C:\FastEdit-test\unknown")] };
        assert_eq!(Listener.take(Action::Status(query)).code, Code::BUSY);
        assert_eq!(Permit::counts(), (1, 0, 0));
        run_posted(&mut app, |_| Permit::counts().0 == 0);
        Permit::assert_empty();
        assert!(app.tab().buf.is_blank() && app.requests.is_empty() && !app.front_requested && app.modals.is_empty());
    }

    #[test]
    fn a_large_or_remote_batch_must_wait_for_confirmation_before_any_open() {
        let _one = posted_alone();
        for files in [vec![opened(r"C:\item.txt"); 101], vec![opened(r"\\offline\share\item.txt")]] {
            let mut app = App::new(Default::default(), 96.0).unwrap();
            let answer = Listener.take(Action::Open(Open { files, temporary: true }));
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
    fn every_server_is_shown_before_the_first_open() {
        let _one = posted_alone();
        let mut a = App::new(Default::default(), 96.0).unwrap();
        let files = (0..9).map(|n| opened(&format!(r"\\host{n}\share\file"))).collect();
        assert_eq!(Listener.take(Action::Open(Open { files, temporary: false })).code, Code::TAKEN);
        run_posted(&mut a, |a| !a.requests.is_empty());
        for n in [0, 8] {
            assert!(!a.open_requests(None));
            let m = a.modals.pop_front().unwrap();
            let crate::app::Ask::Requested(batch, text) = m.ask else { panic!() };
            assert!(text.contains(&format!("host{n}")));
            assert_eq!(a.tabs.len(), 1);
            assert!(a.tab().buf.is_blank());
            if n == 0 {
                a.requests.push_front(batch);
            }
        }
    }

    #[test]
    fn a_confirmed_drive_request_keeps_its_unc_path_for_later_reads() {
        use std::env::{var, VarError};
        let (drive, share) = (var("FASTEDIT_TEST_DRIVE"), var("FASTEDIT_TEST_SHARE"));
        if matches!((&drive, &share), (Err(VarError::NotPresent), Err(VarError::NotPresent))) {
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
        assert_eq!(Listener.take(Action::Open(Open { files, temporary: false })).code, Code::TAKEN);
        run_posted(&mut app, |a| !a.requests.is_empty());
        assert!(!app.open_requests(None));
        let crate::app::Ask::Requested(batch, prompt) = app.modals.pop_front().unwrap().ask else { panic!() };
        assert!(prompt.contains("localhost") && prompt.contains("UNC"));
        assert!(app.tab().buf.is_blank() && app.requests.is_empty());

        // Create the synthetic file only after the consent question.
        use std::io::Write;
        std::fs::File::create_new(&direct).unwrap().write_all(b"sample").unwrap();
        app.requests.push_front(batch);
        assert!(!app.open_requests(None));
        let request = app.tab().session_entry().unwrap().unwrap();
        assert!(request.path.unwrap().eq_ignore_ascii_case(&direct));
        run_posted(&mut app, |a| a.tab().buf.state == crate::tab::State::Ready && a.tab().buf.path.is_some());
        let loaded = app.tab().session_entry().unwrap().unwrap();
        assert!(loaded.path.unwrap().eq_ignore_ascii_case(&direct));
        assert_eq!(app.tab().buf.doc.snapshot().read(0, 6, fastedit_core::Access::Cached).unwrap(), b"sample");
        crate::watch::unwatch(app.id());
        std::fs::remove_file(&direct).unwrap();
    }

    #[test]
    fn the_queue_is_bounded_even_before_the_window_is_ready() {
        let _one = posted_alone();
        let files = vec![opened(&"a".repeat(BYTES / 2)), opened(&"b".repeat(BYTES / 2 + 1))];
        assert_eq!(Listener.take(Action::Open(Open { files, temporary: true })).code, Code::BUSY);
        Permit::assert_empty();
        let mut last = Permit::take(1, BYTES - 1).unwrap();
        assert_eq!(last.reserve(2), Err(Code::BUSY));
        assert!(last.reserve(1).is_ok());
        assert_eq!(last.reserve(1), Err(Code::BUSY));
        drop(last);
        let full = Permit::take(12_000, 8 << 20).unwrap();
        assert!(Permit::take(1, 0).is_none());
        assert!(Permit::take(0, 1).is_none());
        drop(full);
        let slots: Vec<_> = (0..64).map(|_| Permit::take(0, 0).unwrap()).collect();
        assert_eq!(Listener.take(Action::Show {}).code, Code::BUSY);
        drop(slots);
        assert!(Permit::take(1, 1).is_some());
    }
}
