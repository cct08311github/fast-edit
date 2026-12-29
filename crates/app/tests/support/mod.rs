//! Only remove a directory this test created, including during unwinding.
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use fast_protocol::{Answer, Code, Program, Receiver, Request, Server};

mod process;
pub use process::ChildGuard;

struct Nobody;
impl Receiver for Nobody {
    fn offers(&self, _: &str) -> bool {
        false
    }
    fn take(&self, _: Request) -> Answer {
        Code::ACTION.into()
    }
}

pub fn reserve_endpoint() -> std::io::Result<Server> {
    Server::start(Program::FastEdit, Arc::new(Nobody))
}

pub static SERIAL: Mutex<()> = Mutex::new(());

/// The protocol uses a fixed name, even when state storage is private.
/// Serialize these tests and decline to run against an existing listener.
pub fn cold() -> MutexGuard<'static, ()> {
    let guard = SERIAL.lock().unwrap();
    drop(reserve_endpoint().expect("close FastEdit before running this test"));
    guard
}

pub struct Workspace(pub PathBuf);

impl Workspace {
    /// Only the separate test-hooks build accepts this override. Keep the
    /// normal executable tests for paths that never own a session.
    pub fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_fastedit"));
        command.env("FASTEDIT_TEST_APPDATA", &self.0);
        command
    }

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
