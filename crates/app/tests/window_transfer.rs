//! The shipping build ignores FASTEDIT_TEST_APPDATA. Only run that
//! build on a disposable Windows machine. The hooks build verifies
//! session isolation in its own directory.
#![cfg(all(windows, not(feature = "bench")))]
mod support;

use fastedit_core::session::{Entry, FileState, Session};
use fastedit_core::Enc;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::process::Stdio;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::*;

fn state(file: &File) -> FileState {
    let meta = file.metadata().unwrap();
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let mut id = FILE_ID_INFO::default();
    let size = std::mem::size_of_val(&id) as u32;
    let handle = HANDLE(file.as_raw_handle());
    // SAFETY: the test file and both fixed-size result structures are live.
    unsafe {
        GetFileInformationByHandle(handle, &mut info).unwrap();
        GetFileInformationByHandleEx(handle, FileIdInfo, (&mut id as *mut FILE_ID_INFO).cast(), size).unwrap();
    }
    FileState {
        len: meta.len(),
        modified: meta.last_write_time(),
        id: (info.dwVolumeSerialNumber, (info.nFileIndexHigh as u64) << 32 | info.nFileIndexLow as u64),
        identity: Some((id.VolumeSerialNumber, id.FileId.Identifier)),
        encrypted: meta.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED.0 != 0,
    }
}

fn permitted(hooks: bool, actions: bool, runner: Option<&str>, isolated: bool) -> bool {
    hooks || isolated && (!actions || runner == Some("github-hosted"))
}

fn require_isolation() {
    let allowed = permitted(
        cfg!(feature = "test-hooks"),
        std::env::var_os("GITHUB_ACTIONS").is_some(),
        std::env::var("FASTEDIT_TRANSFER_RUNNER").ok().as_deref(),
        std::env::var("FASTEDIT_TRANSFER_ISOLATED").as_deref() == Ok("1"),
    );
    assert!(allowed, "Use --features test-hooks for private state. The normal binary requires a disposable Windows machine and FASTEDIT_TRANSFER_ISOLATED=1. GitHub Actions also requires FASTEDIT_TRANSFER_RUNNER=github-hosted.");
}

#[cfg(feature = "test-hooks")]
fn no_state(private: &support::Workspace) -> bool {
    !private.0.join(r"FastEdit\state").try_exists().unwrap()
}

#[test]
fn the_normal_binary_requires_a_disposable_test_environment() {
    assert!(permitted(true, false, None, false));
    assert!(permitted(true, true, None, false));
    assert!(permitted(false, false, None, true));
    assert!(permitted(false, true, Some("github-hosted"), true));
    for runner in [None, Some("self-hosted"), Some("github-hosted")] {
        assert!(!permitted(false, false, runner, false));
        assert!(!permitted(false, true, runner, false));
    }
    assert!(!permitted(false, true, Some("self-hosted"), true));
    assert!(!permitted(false, true, None, true));
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_session_created_in_the_private_folder_is_detected() {
    let area = support::Workspace::new("session-check");
    assert!(no_state(&area));
    std::fs::create_dir_all(area.0.join(r"FastEdit\state")).unwrap();
    assert!(!no_state(&area));
}

fn transfer(entry: Entry) -> (Option<[u8; 3]>, bool) {
    require_isolation();
    let private = support::Workspace::new("window-state");
    let mut input = vec![1, 0]; // editor read-only, no BOM
    input.extend(Session { tabs: vec![entry], ..Default::default() }.encode().unwrap());
    let mut child = private.command()
        .args(["--new-window", "--from-tab"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let guard = support::ChildGuard(&mut child);
    let mut reader = guard.0.stdout.take().unwrap();
    let mut writer = guard.0.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        writer.write_all(&input).unwrap();
        drop(writer);
        let mut reply = [0; 3];
        // Only a clean EOF before the first byte can be a refusal. A
        // partial marker or a read error is a broken exchange.
        let response = match reader.read(&mut reply[..1]).unwrap() {
            0 => None,
            _ => {
                reader.read_exact(&mut reply[1..]).unwrap();
                Some(reply)
            }
        };
        let _ = tx.send(response);
    });
    let deadline = Instant::now() + Duration::from_secs(20);
    let result = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    if matches!(result, Ok(None)) {
        while guard.0.try_wait().unwrap().is_none() {
            assert!(Instant::now() < deadline, "refusing child did not exit");
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(guard.0.wait().unwrap().code(), Some(2), "unexpected child exit");
    }
    let running = guard.0.try_wait().unwrap().is_none();
    // This test owns the synthetic child, including on timeout.
    drop(guard);
    child.wait().unwrap();
    worker.join().unwrap();
    #[cfg(feature = "test-hooks")]
    assert!(no_state(&private));
    (result.expect("child did not respond or exit"), running)
}

#[test]
fn an_independent_window_acknowledges_only_a_current_saved_file() {
    let _cold = support::cold();
    let dir = support::Workspace::new("transfer");
    let path = dir.0.join("新視窗 & sample.txt");
    let data = "first\r\nsecond\r\n";
    std::fs::write(&path, data).unwrap();
    let stamp = state(&File::open(&path).unwrap());
    let mut entry = Entry {
        path: Some(path.to_str().unwrap().into()),
        stamp: Some(stamp),
        enc: Some(Enc::Utf8),
        caret: 9,
        anchor: 7,
        local_only: true,
        crlf: true,
        ..Default::default()
    };
    assert_eq!(transfer(entry.clone()), (Some(*b"FE1"), true));
    // A caret between CR and LF is adjusted while restoring the view.
    // The child is alive and answered, but a move must retain both tabs.
    assert_eq!(transfer(Entry { caret: 6, ..entry.clone() }), (Some(*b"FE2"), true));
    entry.stamp.as_mut().unwrap().len += 1;
    assert_eq!(transfer(entry), (None, false));
    assert_eq!(std::fs::read(&path).unwrap(), data.as_bytes());
}
