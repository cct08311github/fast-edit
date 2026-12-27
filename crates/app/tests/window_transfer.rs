//! Run the normal executable as an independent child, without a session.
#![cfg(all(windows, not(feature = "bench")))]

use fastedit_core::session::{Entry, FileState, Session};
use fastedit_core::Enc;
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::fs::MetadataExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;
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

fn transfer(entry: Entry) -> (Option<[u8; 3]>, bool) {
    let mut input = vec![1, 0]; // editor read-only, no BOM
    input.extend(Session { tabs: vec![entry], ..Default::default() }.encode().unwrap());
    let mut child = Command::new(env!("CARGO_BIN_EXE_fastedit"))
        .args(["--new-window", "--from-tab"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut reader = child.stdout.take().unwrap();
    let mut writer = child.stdin.take().unwrap();
    let (tx, rx) = mpsc::channel();
    let worker = std::thread::spawn(move || {
        writer.write_all(&input).unwrap();
        drop(writer);
        let mut reply = [0; 3];
        let _ = tx.send(reader.read_exact(&mut reply).ok().map(|_| reply));
    });
    let result = rx.recv_timeout(Duration::from_secs(20));
    let running = child.try_wait().unwrap().is_none();
    // This test owns the synthetic child, including on timeout.
    if running {
        let _ = child.kill();
    }
    child.wait().unwrap();
    worker.join().unwrap();
    (result.expect("child did not respond or exit"), running)
}

#[test]
fn an_independent_window_acknowledges_only_a_current_saved_file() {
    // In the project, like the other tests' files.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join("target").join(format!("fastedit-transfer-{}", std::process::id()));
    std::fs::create_dir_all(dir.parent().unwrap()).unwrap();
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("新視窗 & sample.txt");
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
    entry.stamp.as_mut().unwrap().len += 1;
    assert!(transfer(entry).0.is_none());
    assert_eq!(std::fs::read(&path).unwrap(), data.as_bytes());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
