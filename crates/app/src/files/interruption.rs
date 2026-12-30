//! One-shot faults on the calling test thread. In particular, AfterRename
//! changes only the reply from a successful Windows rename.
use super::*;
use crate::session::tests::Area;
use std::cell::Cell;
use std::fs;
use std::sync::mpsc;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Point {
    AfterBlock,
    Sync,
    /// The last attribute query before replacing an existing document.
    Recheck,
    BeforeRename,
    AfterRename,
    /// A session or preferences file renamed, but not the drafts.
    Published,
    /// Creating a file that has to be encrypted.
    Encrypt,
    /// Looking up a version or checking whether a private copy needs encryption.
    Inspect,
    /// The source-only EFS lookup when saving a document.
    SourceEncryption,
    /// Reading a second sample after the main index is complete.
    ScanSample,
    /// Refreshing the identity after a confirmed document rename.
    PublishedStamp,
    /// Clearing recent paths from the previous generation.
    CleanRecent,
    /// Starting a newly created diagnostic segment.
    LogHeader,
    /// Asking a share what a name leads to.
    Verify,
}

type Fault = (Point, i32, mpsc::Sender<()>);

thread_local! {
    static FAULT: Cell<Option<Fault>> = const { Cell::new(None) };
    static CANCEL_WRITE: Cell<bool> = const { Cell::new(false) };
    static FINISHED: Cell<Option<mpsc::Sender<()>>> = const { Cell::new(None) };
}

pub(super) fn after_block(cancel: Option<&AtomicBool>) -> io::Result<()> {
    at(Point::AfterBlock)?;
    if CANCEL_WRITE.get() {
        assert!(!cancel.unwrap().swap(true, Ordering::Relaxed), "wrote a second block after cancellation");
    }
    Ok(())
}

pub(super) fn before_sync() {
    assert!(!CANCEL_WRITE.get(), "synced a cancelled write");
}

pub(super) fn at(point: Point) -> io::Result<()> {
    if let Some((wanted, code, hit)) = FAULT.take() {
        if wanted == point {
            // If the test already failed, a late writer still gets the
            // intended error instead of panicking on the closed channel.
            let _ = hit.send(());
            return Err(io::Error::from_raw_os_error(code));
        }
        FAULT.set(Some((wanted, code, hit)));
    }
    Ok(())
}

fn armed<T>(fault: Fault, write: impl FnOnce() -> T) -> T {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FAULT.set(None);
        }
    }
    let _clear = Clear;
    assert!(FAULT.replace(Some(fault)).is_none());
    write()
}

/// For background writes the caller processes the reply inside the closure.
/// Dispatching (or even dropping) the job does not count as hitting the fault.
pub(crate) fn fail_at<T>(point: Point, code: i32, write: impl FnOnce() -> T) -> T {
    let (hit, seen) = mpsc::channel();
    let result = armed((point, code, hit), write);
    assert!(seen.try_recv().is_ok(), "did not reach {point:?}");
    result
}

/// Wait for the next real writer to finish without pumping the window's
/// queue. This lets a second operation take its snapshot before the reply.
pub(crate) fn before_reply(start: impl FnOnce()) {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FINISHED.set(None);
        }
    }
    let (done, wait) = mpsc::channel();
    let _clear = Clear;
    assert!(FINISHED.replace(Some(done)).is_none());
    start();
    assert!(FINISHED.take().is_none(), "no writer started");
    wait.recv_timeout(Duration::from_secs(20)).unwrap();
}

pub(super) fn on_writer(job: impl FnOnce()) -> impl FnOnce() {
    let (fault, done) = (FAULT.take(), FINISHED.take());
    move || {
        match fault {
            Some(fault) => armed(fault, job),
            None => job(),
        }
        if let Some(done) = done {
            let _ = done.send(());
        }
    }
}

#[test]
fn a_failed_start_does_not_claim_the_next_writer() {
    let failed = std::panic::catch_unwind(|| before_reply(|| panic!("before dispatch")));
    assert!(failed.is_err());
    before_reply(|| on_writer(|| {})());
}

#[test]
fn only_a_fault_reached_on_the_writer_counts() {
    use std::panic::catch_unwind;
    let unused = catch_unwind(|| fail_at(Point::Sync, 112, || drop(on_writer(|| {}))));
    assert!(unused.is_err());
    let interrupted = catch_unwind(|| fail_at(Point::Sync, 112, || panic!("before sync")));
    assert!(interrupted.is_err());
    assert!(at(Point::Sync).is_ok());
    let (send, late) = mpsc::channel();
    let missed = catch_unwind(|| fail_at(Point::Sync, 112, || {
        send.send(on_writer(|| {
            assert!(at(Point::Sync).is_err_and(|e| e.raw_os_error() == Some(112)));
        })).unwrap();
    }));
    assert!(missed.is_err());
    std::thread::spawn(late.try_recv().unwrap()).join().unwrap();
    fail_at(Point::Sync, 112, || {
        let job = on_writer(|| {
            assert!(at(Point::BeforeRename).is_ok());
            assert!(at(Point::Sync).is_err_and(|e| e.raw_os_error() == Some(112)));
            assert!(at(Point::Sync).is_ok());
        });
        assert!(at(Point::Sync).is_ok());
        std::thread::spawn(job).join().unwrap();
    });
}

#[test]
fn interruption_before_the_switch_leaves_the_original_intact_or_the_new_name_unused() {
    let d = Area::new();
    let path = d.0.join("original.txt");
    let new = d.0.join("new.txt");
    let old = b"original\r\n\xff\0";
    fs::write(&path, old).unwrap();
    let before = FileVersion::capture(&path, false).unwrap().unwrap();
    let mut input = vec![b'x'; 4 << 20];
    input.extend_from_slice(b"\r\n\0\xff");
    let snap = Snapshot::from_source(Source::from_bytes(input, Enc::Utf8), Enc::Utf8);
    for (point, code) in [(Point::AfterBlock, 112), (Point::Sync, 112), (Point::BeforeRename, 64)] {
        let result = fail_at(point, code, || save(&snap, &path, Some(before), false));
        assert!(matches!(result, Err(SaveError::Io(e)) if e.raw_os_error() == Some(code)));
        assert_eq!(fs::read(&path).unwrap(), old);
        assert_eq!(Stamp::of_path(&path).unwrap(), before.stamp);
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
        let result = fail_at(point, code, || save_new(&snap, &new, &Protection::new(false)));
        assert!(matches!(result, Err(SaveError::Io(e)) if e.raw_os_error() == Some(code)));
        assert!(!new.try_exists().unwrap());
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
    }
}

#[test]
fn cancelling_the_first_block_stops_before_another_write_or_sync_and_can_retry() {
    let area = Area::new();
    let path = area.0.join("original");
    for local_only in [false, true] {
        for length in [17, (4 << 20) + 1] {
            fs::write(&path, b"original").unwrap();
            let before = FileVersion::capture(&path, local_only).unwrap().unwrap();
            let data = vec![b'x'; length];
            let update = Snapshot::from_source(Source::from_bytes(data.clone(), Enc::Utf8), Enc::Utf8);
            let cancel = AtomicBool::new(false);
            let write = || save_checked(
                &update, &path, before, None, &Protection::new(false),
                SaveOptions { local_only, cancel: Some(&cancel), owner: None },
            );
            let result = {
                let _armed = tests::scoped(&CANCEL_WRITE, true);
                write()
            };
            assert!(cancel.swap(false, Ordering::Relaxed));
            assert!(matches!(result, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::Interrupted));
            assert_eq!(Stamp::of_path(&path).unwrap(), before.stamp);
            assert_eq!(fs::read(&path).unwrap(), b"original");
            assert_eq!(fs::read_dir(&area.0).unwrap().count(), 1);
            assert!(write().is_ok());
            assert_eq!(fs::read(&path).unwrap(), data);
        }
    }
}

#[test]
fn a_required_but_missing_efs_attribute_stops_publication_before_rename() {
    let area = Area::new();
    let target = area.0.join("existing");
    fs::write(&target, b"original").unwrap();
    let before = Stamp::of_path(&target).unwrap();
    let temp = area.0.join("staging");
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"synthetic").unwrap();
    let staged = store::single_name(&pending.file).unwrap();
    let encrypted = Stamp::of(&pending.file).unwrap().encrypted;
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        assert!(!encrypted, "this case requires a plaintext staging file");
    }
    let required = Protection::new(true);
    let checked = Cell::new(false);
    let result = pending.publish(&staged, &target, Some(before), None, &required, |_, _| {
        checked.set(true);
        Err(SaveError::Changed)
    });
    // An already encrypted test volume can reach the second guard.
    assert_eq!(checked.get(), encrypted);
    if encrypted {
        assert!(matches!(result, Err(SaveError::Changed)));
    } else {
        assert!(matches!(result, Err(SaveError::Io(e)) if e.to_string().contains("加密保護")));
    }
    assert!(required.required());
    assert!(!temp.try_exists().unwrap());
    assert_eq!(Stamp::of_path(&target).unwrap(), before);
    assert_eq!(fs::read(target).unwrap(), b"original");
}

#[test]
fn a_late_encryption_requirement_stops_a_plaintext_replacement() {
    let area = Area::new();
    let target = area.0.join("original");
    fs::write(&target, b"old").unwrap();
    let before = Stamp::of_path(&target).unwrap();
    let temp = area.0.join("staged");
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"plain").unwrap();
    let staged = store::single_name(&pending.file).unwrap();
    let encrypted = Stamp::of(&pending.file).unwrap().encrypted;
    if std::env::var_os("GITHUB_ACTIONS").is_some() {
        assert!(!encrypted, "this case requires a plaintext staging file");
    }
    let required = Protection::new(false);
    let reply = pending.publish(&staged, &target, Some(before), None, &required, |file, _| {
        assert_eq!(Stamp::of(file)?.encrypted, encrypted);
        required.require();
        if encrypted { Err(SaveError::Changed) } else { Ok(None) }
    });
    if encrypted {
        assert!(matches!(reply, Err(SaveError::Changed)));
    } else {
        assert!(matches!(reply, Err(SaveError::Io(e)) if e.to_string().contains("加密保護")));
    }
    assert!(required.required());
    assert_eq!(fs::read(&target).unwrap(), b"old");
    assert_eq!(Stamp::of_path(&target).unwrap(), before);
    assert!(!temp.try_exists().unwrap());
}

#[test]
fn a_confirmed_rename_survives_a_lost_stamp_query() {
    let area = Area::new();
    let path = area.0.join("published");
    let update = Snapshot::from_source(Source::from_bytes(b"edited".to_vec(), Enc::Utf8), Enc::Utf8);
    let result = fail_at(Point::PublishedStamp, 64, || save_new(&update, &path, &Protection::new(false)));
    let Ok(version) = result else { panic!("confirmed publication reported as failed") };
    assert_eq!(fs::read(&path).unwrap(), b"edited");
    assert_eq!(version.stamp, Stamp::of_path(&path).unwrap());
    let Ok(second) = save(&update, &path, Some(version), false) else { panic!("next save failed") };
    assert_eq!(second.stamp, Stamp::of_path(&path).unwrap());
    assert_eq!(fs::read_dir(&area.0).unwrap().count(), 1);
}

#[test]
fn a_transient_check_lock_restarts_verification_but_other_errors_stop() {
    for code in [5, 32, 33, 64] {
        let area = Area::new();
        let path = area.0.join("original");
        fs::write(&path, b"old").unwrap();
        let before = Stamp::of_path(&path).unwrap();
        let temp = area.0.join("temp");
        let mut pending = PendingFile::new(&temp, false).unwrap();
        pending.file.write_all(b"complete").unwrap();
        let staged = store::single_name(&pending.file).unwrap();
        let checks = Cell::new(0);
        let reply = pending.publish(&staged, &path, Some(before), None, &Protection::new(false), |_, _| {
            checks.set(checks.get() + 1);
            if checks.get() == 1 {
                return Err(io::Error::from_raw_os_error(code).into());
            }
            assert_eq!(Stamp::of_path(&path).unwrap(), before);
            Ok(None)
        });
        if matches!(code, 32 | 33) {
            assert_eq!(checks.get(), 2);
            assert!(reply.is_ok());
            assert_eq!(fs::read(path).unwrap(), b"complete");
        } else {
            assert_eq!(checks.get(), 1);
            assert!(matches!(reply, Err(SaveError::Io(e)) if e.raw_os_error() == Some(code)));
            assert_eq!(Stamp::of_path(&path).unwrap(), before);
            assert_eq!(fs::read(path).unwrap(), b"old");
        }
        assert!(!temp.try_exists().unwrap());
    }
}

#[test]
fn an_expired_retry_or_cancelled_document_never_authorizes_a_replacement() {
    let area = Area::new();
    let path = area.0.join("saved");
    let data = vec![b'a'; (1 << 20) + 1];
    fs::write(&path, &data).unwrap();
    let expected = FileVersion::capture(&path, false).unwrap().unwrap();
    let source = Snapshot::from_source(Source::from_bytes(data.clone(), Enc::Utf8), Enc::Utf8);
    let edited = Snapshot::from_source(Source::from_bytes(b"edit".to_vec(), Enc::Utf8), Enc::Utf8);
    let cancel = AtomicBool::new(true);
    let error = FileVersion::hash(&File::open(&path).unwrap(), expected.stamp.len, None, Some(Instant::now())).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    for saved in [None, Some(&source)] {
        let options = SaveOptions { cancel: Some(&cancel), ..Default::default() };
        let result = save_checked(&edited, &path, expected, saved, &Protection::new(false), options);
        assert!(matches!(result, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::Interrupted));
        assert_eq!(Stamp::of_path(&path).unwrap(), expected.stamp);
        assert_eq!(fs::read(&path).unwrap(), data);
        assert_eq!(fs::read_dir(&area.0).unwrap().count(), 1);
    }
    assert!(save(&edited, &path, Some(expected), false).is_ok());
    assert_eq!(fs::read(&path).unwrap(), b"edit");
}

#[test]
fn a_short_writer_lock_during_the_final_byte_check_can_clear_before_retry() {
    for restricted in [false, true] {
        let area = Area::new();
        let path = area.0.join("source");
        fs::write(&path, b"original").unwrap();
        let expected = FileVersion::capture(&path, restricted).unwrap().unwrap();
        let edited = Snapshot::from_source(Source::from_bytes(b"updated".to_vec(), Enc::Utf8), Enc::Utf8);
        let mut options = OpenOptions::new();
        let held = options.write(true).open(&path).unwrap();
        let clear = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            drop(held);
        });
        let write = SaveOptions { local_only: restricted, ..Default::default() };
        let result = save_checked(&edited, &path, expected, None, &Protection::new(false), write);
        clear.join().unwrap();
        assert!(result.is_ok());
        assert_eq!(fs::read(&path).unwrap(), b"updated");
        assert_eq!(fs::read_dir(&area.0).unwrap().count(), 1);
    }
}

#[test]
fn the_confirmed_stamp_is_queried_from_the_renamed_file_itself() {
    let area = Area::new();
    let target = area.0.join("saved");
    let temp = area.0.join("staging");
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"data").unwrap();
    let staged = store::single_name(&pending.file).unwrap();
    let before = Stamp::of(&pending.file).unwrap();
    let result = pending.publish(&staged, &target, None, None, &Protection::new(false), |file, _| {
        file.set_modified(std::time::UNIX_EPOCH + Duration::from_secs(1_600_000_000))?;
        Ok(None)
    });
    let Ok(saved) = result else { panic!("publish failed") };
    assert_ne!(saved.modified, before.modified);
    assert_eq!(saved, Stamp::of_path(&target).unwrap());
    assert_eq!(fs::read(target).unwrap(), b"data");
    assert!(!temp.try_exists().unwrap());
}

#[test]
fn a_replacement_needs_a_complete_file_identity() {
    let valid = (9, [3; 16]);
    assert_eq!(usable_long_id(valid.0, valid.1), Some(valid));
    for (volume, index) in [
        (0, valid.1),
        (u64::MAX, valid.1),
        (9, [0; 16]),
        (9, [255; 16]),
    ] {
        assert_eq!(usable_long_id(volume, index), None);
    }
    for volume in [0, 1, u32::MAX - 1, u32::MAX] {
        for index in [0, 1, u64::MAX - 1, u64::MAX] {
            for identity in [None, Some(valid)] {
                let stamp = Stamp {
                    len: 4,
                    modified: 8,
                    id: (volume, index),
                    identity,
                    encrypted: false,
                };
                let legacy = (1..u32::MAX).contains(&volume) && (1..u64::MAX).contains(&index);
                match replacement_identity(stamp) {
                    Ok(pair) => {
                        assert!(legacy || identity.is_some());
                        assert_eq!(pair, (stamp.id, stamp.identity));
                    }
                    Err(e) => {
                        assert!(!legacy && identity.is_none());
                        assert!(e.to_string().contains("另存新檔"));
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Switch {
    File,
    Missing,
    Link,
    Junction,
    Directory,
}

#[test]
fn replacing_the_target_after_the_last_check_stops_even_a_retry() {
    for restricted in [false, true] {
        for retry in [false, true] {
            replace_after_check(&Area::new().0, restricted, retry, Switch::File);
        }
        for change in [
            Switch::Missing,
            Switch::Link,
            Switch::Junction,
            Switch::Directory,
        ] {
            replace_after_check(&Area::new().0, restricted, false, change);
        }
    }
}

fn replace_after_check(dir: &Path, restricted: bool, retry: bool, change: Switch) {
    let path = dir.join("original");
    let moved = dir.join("moved");
    let other = dir.join("replacement");
    let temp = dir.join("staged");
    let folder = dir.join("folder");
    fs::write(&path, b"same").unwrap();
    let original = Stamp::of_path(&path).unwrap();
    fs::write(&other, b"same").unwrap();
    let time = fs::metadata(&path).unwrap().modified().unwrap();
    OpenOptions::new()
        .write(true)
        .open(&other)
        .unwrap()
        .set_modified(time)
        .unwrap();
    let replacement = Stamp::of_path(&other).unwrap();
    assert_ne!(original.id, replacement.id);
    assert_eq!(
        (original.len, original.modified),
        (replacement.len, replacement.modified)
    );

    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"edits").unwrap();
    let staged = real_path(&pending.file).unwrap();
    let on_share = dir
        .to_string_lossy()
        .starts_with(r"\\localhost\fastedit-test-");
    assert_ne!(crate::instance::local_disk_name(&staged), on_share);
    let mut pin = restricted.then(|| crate::instance::local::pin_for_save(&path).unwrap());
    if let Some(pin) = &mut pin {
        pin.prepare_rename().unwrap();
    }
    let dest = pin.as_ref().map_or(path.as_path(), |p| p.path());
    let checks = Cell::new(0);
    let lock = Cell::new(None);
    let result = pending.publish(
        &staged,
        dest,
        Some(original),
        pin.as_ref(),
        &Protection::new(false),
        |_, _| {
            checks.set(checks.get() + 1);
            drop(lock.take());
            assert_eq!(Stamp::of_path(&path).unwrap(), original);
            if retry && checks.get() == 1 {
                // Force the OS to refuse the first rename, including over SMB.
                lock.set(Some(
                    OpenOptions::new().read(true).share_mode(0).open(&path)?,
                ));
                return Ok(None);
            }
            fs::rename(&path, &moved)?;
            match change {
                Switch::File => fs::rename(&other, &path)?,
                Switch::Missing => {}
                // Following this link would give the expected identity.
                Switch::Link => std::os::windows::fs::symlink_file(&moved, &path)?,
                Switch::Junction => {
                    fs::create_dir(&folder)?;
                    fs::write(folder.join("kept"), b"kept")?;
                    tests::junction(&path, &folder);
                }
                Switch::Directory => fs::create_dir(&path)?,
            }
            Ok(None)
        },
    );
    assert!(
        matches!(result, Err(SaveError::Changed)),
        "{change:?}, restricted={restricted}, retry={retry}"
    );
    assert_eq!(checks.get(), 1 + usize::from(retry));
    assert_eq!(Stamp::of_path(&moved).unwrap(), original);
    assert_eq!(fs::read(&moved).unwrap(), b"same");
    let kept = if matches!(change, Switch::File) {
        &path
    } else {
        &other
    };
    assert_eq!(Stamp::of_path(kept).unwrap(), replacement);
    assert_eq!(fs::read(kept).unwrap(), b"same");
    match change {
        Switch::File => assert!(!other.try_exists().unwrap()),
        Switch::Missing => assert!(!path.try_exists().unwrap()),
        Switch::Link => {
            assert!(fs::symlink_metadata(&path).unwrap().is_symlink());
            assert_eq!(fs::read(&path).unwrap(), b"same");
        }
        Switch::Junction => {
            assert!(fs::read_link(&path).is_ok());
            assert_eq!(fs::read(folder.join("kept")).unwrap(), b"kept");
        }
        Switch::Directory => assert!(path.is_dir()),
    }
    assert!(!temp.try_exists().unwrap());
}

#[test]
fn a_local_sharing_conflict_rechecks_the_target_before_retrying() {
    for changed in [false, true] {
        local_conflict(changed);
    }
}

fn local_conflict(changed: bool) {
    let d = Area::new();
    let path = d.0.join("locked.txt");
    fs::write(&path, b"original").unwrap();
    let original = Stamp::of_path(&path).unwrap();
    let lock = Cell::new(Some(OpenOptions::new().read(true).share_mode(0).open(&path).unwrap()));
    let temp = d.0.join("writing");
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"complete").unwrap();
    let staged = real_path(&pending.file).unwrap();
    let checks = Cell::new(0);
    let result = pending.publish(
        &staged,
        &path,
        Some(original),
        None,
        &Protection::new(false),
        |_, _| {
            checks.set(checks.get() + 1);
            if checks.get() == 2 {
                drop(lock.take());
                assert_eq!(fs::read(&path).unwrap(), b"original");
                if changed {
                    return Err(SaveError::Changed);
                }
            }
            Ok(None)
        },
    );
    if changed {
        assert!(matches!(result, Err(SaveError::Changed)));
        assert_eq!(checks.get(), 2);
        assert_eq!(fs::read(&path).unwrap(), b"original");
    } else {
        assert!(result.is_ok() && checks.get() >= 2);
        assert_eq!(fs::read(&path).unwrap(), b"complete");
    }
    assert!(!temp.try_exists().unwrap());
}

#[test]
fn an_uncertain_staging_name_prevents_both_cleanup_and_retry() {
    for staged in [r"\Device\Mup\host\share\writing", r"\Device\Unknown\writing", r"\Device\HarddiskVolume3\other"] {
        // The synthetic name is only the recorded observation. No share is accessed.
        for locked in [false, true] {
            unconfirmed(Some(Path::new(staged)), locked);
        }
    }
    // Even a case-only difference from the actual name is inconclusive.
    for locked in [false, true] {
        unconfirmed(None, locked);
    }
}

fn unconfirmed(staged: Option<&Path>, locked: bool) {
    let d = Area::new();
    let path = d.0.join("occupied.txt");
    let temp = d.0.join("writing");
    fs::write(&path, b"original").unwrap();
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"complete").unwrap();
    let observed = store::single_name(&pending.file).unwrap();
    let alternate = observed.with_file_name("WRITING");
    assert!(same_path(&observed, &alternate));
    assert_ne!(observed.as_os_str(), alternate.as_os_str());
    let staged = staged.unwrap_or(&alternate);
    let original = locked.then(|| Stamp::of_path(&path).unwrap());
    let lock = locked.then(|| OpenOptions::new().read(true).share_mode(0).open(&path).unwrap());
    let checks = Cell::new(0);
    let publish = || {
        pending.publish(
            staged,
            &path,
            original,
            None,
            &Protection::new(false),
            |_, _| {
                checks.set(checks.get() + 1);
                Ok(None)
            },
        )
    };
    // A refusal from anything but a local disk is asked about again. Here
    // that cannot be answered.
    let result = if locked && !crate::instance::local_disk_name(staged) {
        fail_at(Point::Verify, 5, publish)
    } else {
        publish()
    };
    drop(lock);
    assert!(matches!(result, Err(SaveError::Unconfirmed(..))));
    assert_eq!(checks.get(), 1);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read(&temp).unwrap(), b"complete");
}

/// With the target held open, every attempt is refused. After asking again
/// that nothing moved, it retries, then fails for certain and leaves nothing.
fn refused_and_cleaned(target: &Path, staged: Option<&Path>) {
    let temp = target.with_extension("staged");
    let before = fs::read(target).unwrap();
    let original = Stamp::of_path(target).unwrap();
    let lock = OpenOptions::new().read(true).share_mode(0).open(target).unwrap();
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"complete").unwrap();
    let staged = staged.map_or_else(|| store::single_name(&pending.file).unwrap(), Path::to_owned);
    assert!(!crate::instance::local_disk_name(&staged));
    let checks = Cell::new(0);
    let result = pending.publish(
        &staged,
        target,
        Some(original),
        None,
        &Protection::new(false),
        |_, _| {
            checks.set(checks.get() + 1);
            Ok(None)
        },
    );
    assert!(
        matches!(result, Err(SaveError::Io(e)) if matches!(e.raw_os_error(), Some(5 | 32 | 33)))
    );
    assert_eq!(checks.get(), 10);
    assert!(!temp.try_exists().unwrap());
    drop(lock);
    assert_eq!(fs::read(target).unwrap(), before);
}

/// Create only. The competing file appears after writing, or the server
/// changes the name successfully and the response never reaches the writer.
fn new_name_on_share(dir: &Path) {
    #[derive(Clone, Copy)]
    enum Case {
        Occupied,
        Unknown,
        WrongSpelling,
        WrongFolder,
        OwnName,
        LostReply(i32),
    }
    use Case::*;
    let mine = b"new\r\n\0\xff";
    let theirs = b"other\r\n\0\xfe";
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    let temp = dir.join("writing");
    for case in [
        Occupied,
        Unknown,
        WrongSpelling,
        WrongFolder,
        OwnName,
        LostReply(64),
        LostReply(183),
    ] {
        let name = if matches!(case, WrongFolder) {
            other.join("result")
        } else {
            dir.join("result")
        };
        let mut pending = PendingFile::new(&temp, false).unwrap();
        pending.file.write_all(mine).unwrap();
        let mut staged = store::single_name(&pending.file).unwrap();
        assert!(!crate::instance::local_disk_name(&staged));
        // The writer still has share_mode(0). The second handle asks only
        // for attributes, as in the existing share refusal checks.
        let ours = identity(&pending.file).expect("file identity on the loopback share");
        assert_eq!(holder(&temp), Some(Some(ours)));
        if matches!(case, WrongSpelling) {
            let alternate = staged.with_file_name("WRITING");
            assert!(same_path(&staged, &alternate));
            assert_ne!(staged.as_os_str(), alternate.as_os_str());
            staged = alternate;
        }
        let checks = Cell::new(0);
        let target = if matches!(case, OwnName) {
            &temp
        } else {
            &name
        };
        let publish = || {
            pending.publish(&staged, target, None, None, &Protection::new(false), |_, _| {
                checks.set(checks.get() + 1);
                if matches!(case, Occupied | Unknown | WrongSpelling | WrongFolder) {
                    File::create_new(target)?.write_all(theirs)?;
                }
                Ok(None)
            })
        };
        let result = match case {
            Unknown => fail_at(Point::Verify, 5, publish),
            LostReply(code) => fail_at(Point::AfterRename, code, publish),
            _ => publish(),
        };
        assert_eq!(checks.get(), 1);
        if matches!(case, Occupied) {
            assert!(
                matches!(result, Err(SaveError::Io(e)) if e.to_string().contains("目標已存在"))
            );
        } else {
            assert!(matches!(result, Err(SaveError::Unconfirmed(..))));
        }
        match case {
            OwnName => assert!(!name.try_exists().unwrap()),
            LostReply(_) => assert_eq!(fs::read(&name).unwrap(), mine),
            _ => assert_eq!(fs::read(&name).unwrap(), theirs),
        }
        if matches!(case, Unknown | WrongSpelling | WrongFolder | OwnName) {
            assert_eq!(fs::read(&temp).unwrap(), mine);
            fs::remove_file(&temp).unwrap();
        } else {
            assert!(!temp.try_exists().unwrap());
        }
        if !matches!(case, OwnName) {
            fs::remove_file(&name).unwrap();
        }
    }
    fs::remove_dir(other).unwrap();
}

/// Use the existing loopback share fixture.
pub(super) fn locked_share(target: &Path) {
    let dir = target.with_extension("new");
    fs::create_dir(&dir).unwrap();
    new_name_on_share(&dir);
    fs::remove_dir(dir).unwrap();
    for retry in [false, true] {
        let dir = target.with_extension(if retry { "retry" } else { "first" });
        fs::create_dir(&dir).unwrap();
        replace_after_check(&dir, false, retry, Switch::File);
        fs::remove_file(dir.join("moved")).unwrap();
        fs::remove_file(dir.join("original")).unwrap();
        fs::remove_dir(dir).unwrap();
    }
    refused_and_cleaned(target, None);
    // The same share, but the question cannot be answered.
    let temp = target.with_extension("staged");
    let lock = OpenOptions::new().read(true).share_mode(0).open(target).unwrap();
    let mut pending = PendingFile::new(&temp, false).unwrap();
    pending.file.write_all(b"complete").unwrap();
    pending.sync().unwrap();
    let staged = store::single_name(&pending.file).unwrap();
    assert!(fail_at(Point::Verify, 5, || pending.rename(&staged, target, true)).is_err());
    assert_eq!(store::single_name(&pending.file).unwrap(), staged);
    assert!(!pending.cleanup);
    // Both handles still belong to the test, and the destination remains locked.
    delete(&pending.file).unwrap();
    drop(pending);
    drop(lock);
    assert_eq!(fs::read(target).unwrap(), b"x");
    super::streams::tests::on_share(target);
}

/// Without a share: the recorded name says the file is not on a local disk.
#[test]
fn a_refusal_that_can_be_checked_again_is_retried_and_cleaned() {
    let d = Area::new();
    let target = d.0.join("occupied.txt");
    fs::write(&target, b"original").unwrap();
    refused_and_cleaned(&target, Some(Path::new(r"\Device\Mup\host\share\occupied.staged")));
    assert_eq!(fs::read_dir(&d.0).unwrap().count(), 1);
}

#[test]
fn a_lost_rename_reply_never_deletes_or_retries_the_published_document() {
    let input = b"new version\r\n\0\xff";
    let snap = Snapshot::from_source(Source::from_bytes(input.to_vec(), Enc::Utf8), Enc::Utf8);
    // Cover every retryable local lock error as well as a lost connection.
    for code in [64, 5, 32, 33] {
        let d = Area::new();
        let path = d.0.join("original.txt");
        let new = d.0.join("new.txt");
        fs::write(&path, b"initial").unwrap();
        let before = FileVersion::capture(&path, false).unwrap().unwrap();
        let result = fail_at(Point::AfterRename, code, || save(&snap, &path, Some(before), false));
        assert!(matches!(result, Err(SaveError::Unconfirmed(e, _)) if e.raw_os_error() == Some(code)));
        assert_eq!(fs::read(&path).unwrap(), input);
        assert_ne!(Stamp::of_path(&path).unwrap().id, before.stamp.id);
        let result = fail_at(Point::AfterRename, code, || save_new(&snap, &new, &Protection::new(false)));
        assert!(matches!(result, Err(SaveError::Unconfirmed(e, _)) if e.raw_os_error() == Some(code)));
        assert_eq!(fs::read(&new).unwrap(), input);
        assert_eq!(fs::read_dir(&d.0).unwrap().count(), 2);
    }
}
