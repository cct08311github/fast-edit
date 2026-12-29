//! Only remove a directory this test created, including during unwinding.
use std::fs;
use std::path::PathBuf;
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

pub struct Workspace(pub PathBuf);

impl Workspace {
    pub fn new(label: &str) -> Self {
        assert!(label
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-'));
        let root = std::path::absolute(env!("CARGO_TARGET_TMPDIR")).unwrap();
        fs::create_dir_all(&root).unwrap();
        let pid = std::process::id();
        for serial in 0..1024 {
            let path = root.join(format!("fastedit-{label}-{pid}-{serial}"));
            match fs::create_dir(&path) {
                Ok(()) => return Self(path),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => panic!("creating test directory: {e}"),
            }
        }
        panic!("no free test directory")
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        if let Err(e) = fs::remove_dir_all(&self.0) {
            if !std::thread::panicking() {
                panic!("removing test directory: {e}");
            }
        }
    }
}
