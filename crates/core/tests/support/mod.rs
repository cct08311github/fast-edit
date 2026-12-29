use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Keep the guard alive longer than the handles opened by the test.
pub struct TempFile(PathBuf);

impl TempFile {
    pub fn new(name: &str, data: &[u8]) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let dir = option_env!("CARGO_TARGET_TMPDIR").map(PathBuf::from)
            .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-scratch"));
        std::fs::create_dir_all(&dir).unwrap();
        loop {
            let seq = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("fastedit-{}-{seq}-{name}.tmp", std::process::id()));
            let file = match OpenOptions::new().create_new(true).write(true).open(&path) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                result => result.unwrap(),
            };
            let guard = Self(path);
            let mut writer = file;
            writer.write_all(data).unwrap();
            return guard;
        }
    }
}

impl std::ops::Deref for TempFile {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.0
    }
}

impl AsRef<Path> for TempFile {
    fn as_ref(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.0) {
            if !std::thread::panicking() {
                panic!("could not clean up a test file: {error}");
            }
        }
    }
}
