//! The file worker may withdraw a queued move only before the window
//! claims it. The pipe has its own deadline and never waits for cleanup.
use fast_protocol::Answer;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::Instant;

pub(super) struct MoveCommit {
    until: Instant,
    decided: AtomicBool,
    #[cfg(test)]
    waiting: Option<std::sync::mpsc::Sender<()>>,
}

impl MoveCommit {
    pub(super) fn new(until: Instant) -> Arc<Self> {
        Arc::new(Self {
            until,
            decided: AtomicBool::new(false),
            #[cfg(test)]
            waiting: None,
        })
    }

    /// Check the time after winning the race, before touching any tab.
    pub(super) fn begin(&self) -> bool {
        !self.decided.swap(true, Ordering::AcqRel) && Instant::now() < self.until
    }

    pub(super) fn wait(&self, completed: Receiver<Answer>) -> Option<Answer> {
        match completed.recv_timeout(self.until.saturating_duration_since(Instant::now())) {
            Ok(answer) => Some(answer),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => self.withdraw(completed),
        }
    }

    fn withdraw(&self, completed: Receiver<Answer>) -> Option<Answer> {
        if self.decided.swap(true, Ordering::AcqRel) {
            // Only the window owns the sender. Keep the file handles
            // until it finishes applying the move or drops the sender.
            #[cfg(test)]
            if let Some(ready) = &self.waiting {
                ready.send(()).unwrap();
            }
            completed.recv().ok()
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use fast_protocol::Code;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn withdrawal_excludes_a_late_window_even_before_its_clock_check() {
        let pending = MoveCommit::new(Instant::now() + Duration::from_secs(30));
        let (tx, rx) = mpsc::sync_channel(1);
        assert_eq!(pending.withdraw(rx), None);
        assert!(!pending.begin());
        assert!(tx.send(Code::TAKEN.into()).is_err());
    }

    #[test]
    fn an_expired_or_dropped_callback_never_commits() {
        let expired = MoveCommit::new(Instant::now());
        let (_tx, rx) = mpsc::sync_channel(1);
        assert_eq!(expired.wait(rx), None);
        assert!(!expired.begin());
        assert!(!MoveCommit::new(Instant::now()).begin());
        let pending = MoveCommit::new(Instant::now() + Duration::from_secs(30));
        let (tx, rx) = mpsc::sync_channel(1);
        drop(tx);
        assert_eq!(pending.wait(rx), None);
    }

    #[test]
    fn a_prompt_reply_is_delivered() {
        let pending = MoveCommit::new(Instant::now() + Duration::from_secs(30));
        let (tx, rx) = mpsc::sync_channel(1);
        assert!(pending.begin());
        assert!(!pending.begin());
        tx.send(Code::TAKEN.into()).unwrap();
        assert_eq!(pending.wait(rx), Some(Code::TAKEN.into()));
    }

    // Advance the deadline after the window claims the move. Do not
    // infer from a sleep that the worker has reached the timeout branch.
    fn claimed() -> (Arc<MoveCommit>, Receiver<()>) {
        let mut pending = MoveCommit::new(Instant::now() + Duration::from_secs(30));
        assert!(pending.begin());
        let (tx, rx) = mpsc::channel();
        let state = Arc::get_mut(&mut pending).unwrap();
        state.until = Instant::now();
        state.waiting = Some(tx);
        (pending, rx)
    }

    #[test]
    fn a_claimed_move_waits_for_the_result_even_on_timeout() {
        let (pending, waiting) = claimed();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || pending.wait(rx));
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        tx.send(Code::CHECK_FAILED.into()).unwrap();
        assert_eq!(worker.join().unwrap(), Some(Code::CHECK_FAILED.into()));
    }

    #[test]
    #[cfg(windows)]
    fn the_destination_stays_pinned_until_the_window_releases_it() {
        use crate::{instance::local, session::tests::Area};
        use std::{fs, path::PathBuf};

        let dir = Area::new();
        let path = PathBuf::from(dir.entry(1).path.unwrap());
        let other = dir.0.join("moved");
        let pin = local::pin(&path).unwrap();
        let (pending, waiting) = claimed();
        let (tx, rx) = mpsc::sync_channel(1);
        let worker = std::thread::spawn(move || {
            let answer = pending.wait(rx);
            drop(pin);
            answer
        });
        waiting.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(!worker.is_finished());
        assert!(fs::rename(&path, &other).is_err());
        assert!(fs::OpenOptions::new().write(true).open(&path).is_err());
        // Even a callback that abandons its update must release the pin.
        drop(tx);
        assert_eq!(worker.join().unwrap(), None);
        fs::rename(&path, &other).unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&other).is_ok());
    }
}
