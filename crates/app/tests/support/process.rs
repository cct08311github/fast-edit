use std::process::Child;

/// Reap a process started by this test even if an assertion or pipe setup fails.
pub struct ChildGuard<'a>(pub &'a mut Child);

impl Drop for ChildGuard<'_> {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}
