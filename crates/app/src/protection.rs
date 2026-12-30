//! Order EFS publication and checkpoint commits for one document.
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The UI can raise or read the requirement without waiting for I/O.
/// A checkpoint queued before the save shares the same decision.
#[derive(Default)]
pub(crate) struct Protection {
    encrypted: AtomicBool,
    committing: Arc<Mutex<()>>,
}

impl Protection {
    pub fn new(encrypted: bool) -> Self {
        Self { encrypted: AtomicBool::new(encrypted), ..Self::default() }
    }

    /// A failed save can stop before before_rename. Its checkpoint may
    /// still be committing, even after the user has started another save.
    pub fn next_attempt(&self, source_encrypted: bool) -> Self {
        // Retire the old permission before a retry can raise a separate
        // flag. Queued plaintext checkpoints still refer to this instance.
        self.require();
        Self { encrypted: AtomicBool::new(source_encrypted), committing: self.committing.clone() }
    }

    pub fn required(&self) -> bool {
        self.encrypted.load(Ordering::Acquire)
    }

    pub fn require(&self) {
        self.encrypted.store(true, Ordering::Release);
    }

    fn lock(&self) -> io::Result<MutexGuard<'_, ()>> {
        self.committing.lock().map_err(|_| io::Error::other(
            "無法確認草稿保護狀態。請保留頁籤，確認已安全另存副本後再重新啟動。"
        ))
    }

    /// Only workers take this lock. Hold it from the last EFS check
    /// through publication of the session that references the draft.
    pub fn checkpoint(&self) -> io::Result<Option<MutexGuard<'_, ()>>> {
        if self.required() {
            return Ok(None);
        }
        let guard = self.lock()?;
        Ok((!self.required()).then_some(guard))
    }

    /// A new file can inherit EFS from its parent. Before renaming it,
    /// let an older plaintext checkpoint commit or abort. Keep no lock
    /// during the rename or across any access to the original.
    pub fn before_rename(&self, encrypted: bool) -> io::Result<()> {
        if encrypted {
            self.require();
            drop(self.lock()?);
        } else if self.required() {
            return Err(io::Error::other("未能確認加密保護，沒有取代檔案"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn a_failed_commit_barrier_stays_closed_across_retries() {
        let source = Protection::new(false);
        let failure = std::panic::catch_unwind(|| {
            let _guard = source.checkpoint().unwrap().unwrap();
            panic!("interrupted commit");
        });
        assert!(failure.is_err());
        let retry = source.next_attempt(false);
        let why = retry.checkpoint().unwrap_err().to_string();
        assert!(why.contains("保護") && why.contains("另存"));
        assert!(retry.before_rename(true).is_err());
        assert!(retry.required());
        assert!(retry.before_rename(false).is_err());
        assert!(retry.next_attempt(false).checkpoint().is_err());
    }

    #[test]
    fn a_confirmed_source_upgrade_survives_the_retry_boundary() {
        let first = Protection::new(true);
        let retry = first.next_attempt(true);
        assert!(retry.checkpoint().unwrap().is_none());
        assert!(retry.before_rename(false).is_err());
        assert!(first.checkpoint().unwrap().is_none());
    }

    #[test]
    fn a_retry_retires_any_uncommitted_plain_checkpoint_without_a_precondition() {
        let first = Protection::new(false);
        let retry = first.next_attempt(false);
        retry.before_rename(true).unwrap();
        assert!(first.checkpoint().unwrap().is_none());
        assert!(first.before_rename(false).is_err());
    }

    #[test]
    fn a_retry_shares_the_barrier_but_never_clears_a_queued_requirement() {
        let first = Protection::new(false);
        let plain = first.checkpoint().unwrap().unwrap();
        first.require();
        let retry = first.next_attempt(false);
        assert!(!retry.required() && first.required());
        assert!(matches!(retry.committing.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
        drop(plain);
        retry.before_rename(true).unwrap();
        assert!(retry.checkpoint().unwrap().is_none());
        assert!(first.checkpoint().unwrap().is_none());
    }

    #[test]
    fn an_earlier_plaintext_checkpoint_finishes_before_the_encrypted_rename() {
        let draft = Protection::new(false);
        let plain = draft.checkpoint().unwrap().unwrap();
        let (sent, received) = mpsc::channel();
        std::thread::scope(|threads| {
            let d = &draft;
            threads.spawn(move || sent.send(d.before_rename(true)).unwrap());
            let deadline = Instant::now() + Duration::from_secs(10);
            while !draft.required() {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            assert!(matches!(received.try_recv(), Err(mpsc::TryRecvError::Empty)));
            assert!(draft.before_rename(false).is_err());
            assert!(draft.checkpoint().unwrap().is_none());
            Protection::default().before_rename(true).unwrap();
            drop(plain);
            received.recv_timeout(Duration::from_secs(10)).unwrap().unwrap();
        });
        assert!(draft.required());
    }
}
