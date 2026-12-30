use super::*;
use std::cell::Cell;

#[test]
fn only_the_open_of_the_new_empty_efs_file_retries_short_locks() {
    for code in [5, 32, 33, 64, 112] {
        for available in [false, true] {
            let mut attempts = 0;
            let mut waits = vec![];
            let result = acquire_with_retry(|| {
                attempts += 1;
                if available && attempts == 3 { Ok(42) } else { Err(io::Error::from_raw_os_error(code)) }
            }, |delay| waits.push(delay.as_millis()));
            if matches!(code, 32 | 33) {
                if available {
                    assert_eq!(result.unwrap(), 42);
                    assert_eq!(waits, [10, 20]);
                } else {
                    assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
                    assert_eq!(waits, [10, 20, 40]);
                }
            } else {
                assert_eq!(result.unwrap_err().raw_os_error(), Some(code));
                assert!(waits.is_empty());
            }
            assert_eq!(attempts, 1 + waits.len());
        }
    }
    let message = not_acquired(io::Error::from_raw_os_error(5));
    assert_eq!(message.kind(), io::ErrorKind::PermissionDenied);
    assert!(message.to_string().contains("空白") && message.to_string().contains("未寫入"));
}
thread_local! { static CHANGE: Cell<u8> = const { Cell::new(0) }; }

#[test]
fn failures_keep_the_windows_error_category_and_explanation() {
    assert!(status("test", 0).is_ok());
    for code in [5, 32, 80, 183] {
        let err = status("test", code).unwrap_err();
        assert_eq!(err.kind(), io::Error::from_raw_os_error(code as i32).kind());
        let detail = err.to_string();
        assert!(detail.contains("EFS") && detail.contains("test") && detail.contains(&code.to_string()));
    }
}

#[test]
fn missing_users_and_missing_identity_cannot_authorize_an_efs_copy() {
    assert!(empty_list(false).is_err());
    assert!(empty_list(true).unwrap().is_empty());
    let area = crate::session::tests::Area::new();
    let from = area.0.join("source");
    let to = area.0.join("temporary");
    std::fs::write(&from, b"original").unwrap();
    let stamp = Stamp { identity: None, ..Stamp::of_path(&from).unwrap() };
    let result = grants(&[1], &[]).duplicate(&from, &to, stamp);
    assert!(result.is_err_and(|e| e.to_string().contains("EFS 授權")));
    assert!(!to.try_exists().unwrap());
    assert_eq!(std::fs::read(from).unwrap(), b"original");
}

#[test]
fn ordinary_efs_calls_use_the_held_file_even_if_an_entry_junction_changes() {
    use std::fs;
    let area = crate::session::tests::Area::new();
    let root = area.0.join("physical");
    let other = area.0.join("other");
    let link = area.0.join("via");
    for dir in [&root, &other] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(root.join("data"), b"first").unwrap();
    fs::write(other.join("data"), b"other").unwrap();
    crate::files::tests::junction(&link, &root);
    let path = link.join("data");
    let seen = fs::File::open(&path).unwrap();
    assert_eq!(with_original(&path, &seen, |resolved| fs::read(resolved)).unwrap(), b"first");
    let called = Cell::new(false);
    let answer = with_original(&path, &seen, |resolved| {
        called.set(true);
        assert!(fs::rename(&root, area.0.join("moved")).is_err());
        assert!(fs::rename(root.join("data"), root.join("moved")).is_err());
        fs::remove_dir(&link).unwrap();
        crate::files::tests::junction(&link, &other);
        assert_eq!(fs::read(resolved).unwrap(), b"first");
        assert_eq!(fs::read(&path).unwrap(), b"other");
        Ok(())
    });
    assert!(called.get() && answer.is_err());
    assert!(with_original(&path, &seen, |_| -> io::Result<()> { panic!("changed source") }).is_err());
    assert_eq!(fs::read(root.join("data")).unwrap(), b"first");
    assert_eq!(fs::read(other.join("data")).unwrap(), b"other");
    fs::remove_dir(&link).unwrap();
}

/// A second empty, encrypted sibling can have exactly the same grants
/// and effective permissions. Only the matching creation may claim it.
pub(in crate::files) fn check_swapped_file(grants: &Grants, source: &Path, stamp: Stamp) {
    let first = source.with_file_name("first.tmp");
    let moved = source.with_file_name("moved.tmp");
    let original = Grants::create_empty(source, &first).unwrap();
    std::fs::rename(&first, &moved).unwrap();
    let second = Grants::create_empty(source, &first).unwrap();
    let other = Stamp::of_path(&first).unwrap();
    let id = stamp.identity.unwrap();
    assert!(grants.acquire(source, &first, id, &original).is_err());
    assert_eq!(Stamp::of_path(&first).unwrap(), other);
    assert_eq!(Stamp::of_path(source).unwrap(), stamp);
    let pending = grants.acquire(source, &first, id, &second).unwrap();
    // An incoming reader cannot withhold delete sharing from the writer.
    let reader = OpenOptions::new().read(true).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).open(&first);
    assert_eq!(reader.unwrap_err().raw_os_error(), Some(32));
    drop(pending);
    drop(grants.acquire(source, &moved, id, &original).unwrap());
    assert!(!first.exists() && !moved.exists());
    // A check that fails once the file is known to be ours removes it.
    let shield = Grants::create_empty(source, &first).unwrap();
    assert!(grants.acquire(source, &first, (id.0 ^ 1, id.1), &shield).is_err());
    assert!(!first.exists());
}

/// Add a synthetic extra recipient to one otherwise real Windows query.
/// This changes only the observation, never a certificate or a grant.
pub(super) fn simulate_change(mut users: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let query = CHANGE.get();
    if query != 0 {
        CHANGE.set(query - 1);
        if query == 1 {
            users.push(vec![0x7f; 20]);
        }
    }
    users
}

#[must_use = "keep the guard alive until the change has been observed"]
pub(in crate::files) fn change_at(n: u8) -> impl Drop {
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            CHANGE.set(0);
        }
    }
    assert_eq!(CHANGE.get(), 0);
    CHANGE.set(n);
    Clear
}

pub(in crate::files) fn was_observed() -> bool {
    CHANGE.get() == 0
}

#[test]
fn an_interrupted_change_does_not_affect_later_queries() {
    let failed = std::panic::catch_unwind(|| {
        let _change = change_at(2);
        assert!(simulate_change(Vec::new()).is_empty());
        panic!("before the second query");
    });
    assert!(failed.is_err());
    assert!(simulate_change(Vec::new()).is_empty());
    let _change = change_at(1);
    assert_eq!(simulate_change(Vec::new()), [vec![0x7f; 20]]);
    assert!(was_observed());
}

fn grants(users: &[u8], recovery: &[u8]) -> Grants {
    let make = |ids: &[u8]| ids.iter().map(|&id| vec![id; 20]).collect();
    Grants { users: make(users), recovery: make(recovery) }
}

#[test]
fn two_users_must_keep_the_same_certificates_and_recovery_agents() {
    let original = grants(&[1, 2], &[3, 4]);
    assert!(original.same(&grants(&[1, 2], &[3, 4])).is_ok());
    for other in [
        grants(&[1], &[3, 4]),
        grants(&[1, 1], &[3, 4]),
        grants(&[1, 5], &[3, 4]),
        grants(&[1, 2, 3], &[3, 4]),
        grants(&[1, 2], &[3, 5]),
        grants(&[1, 2], &[]),
        grants(&[3, 4], &[1, 2]),
    ] {
        assert!(original.same(&other).is_err());
    }
    assert!(grants(&[], &[]).same(&grants(&[], &[])).is_err());
}

#[test]
fn the_whole_hash_list_is_copied_independent_of_windows_order() {
    let mut data = [[2u8; 20], [1u8; 20]];
    let mut blobs = data.each_mut().map(|b| EFS_HASH_BLOB { pbData: b.as_mut_ptr(), cbData: b.len() as u32 });
    let mut certs = blobs.each_mut().map(|b| ENCRYPTION_CERTIFICATE_HASH { pHash: b, ..Default::default() });
    let mut entries = certs.each_mut().map(|e| e as *mut _);
    let list = ENCRYPTION_CERTIFICATE_HASH_LIST { nCert_Hash: 2, pUsers: entries.as_mut_ptr() };
    // SAFETY: the complete arrays, pointers and hash data live on this stack.
    let got = unsafe { identities(&list) }.unwrap();
    data.fill([0; 20]);
    assert_eq!(got, grants(&[1, 2], &[]).users);
}

/// Run separately; the PowerShell harness checks real reads by both
/// accounts before and after this test and owns the entire fixture.
#[cfg(feature = "efs-ci")]
#[test]
fn two_accounts_keep_access_after_save() {
    use crate::files::{interruption::{fail_at, Point}, save, SaveError, Stamp};
    use crate::instance::local;
    use fastedit_core::{Enc, Snapshot, Source};
    use std::env;
    use std::io::Read;
    use std::path::PathBuf;

    for (key, expected) in [
        ("GITHUB_ACTIONS", "true"),
        ("RUNNER_OS", "Windows"),
        ("FASTEDIT_EFS_RUNNER", "github-hosted"),
        ("FASTEDIT_EFS_ISOLATED", "1"),
    ] {
        assert!(env::var(key).is_ok_and(|v| v == expected));
    }
    let path = PathBuf::from(env::var_os("FASTEDIT_EFS_FIXTURE").expect("fixture not provided"));
    let root = PathBuf::from(env::var_os("GITHUB_WORKSPACE").expect("workspace not provided"));
    let parent = path.parent().unwrap();
    assert!(path.is_absolute() && path.file_name().unwrap() == "sample.txt");
    assert!(parent.parent().unwrap() == root.join("target"));
    let suffix = parent.file_name().unwrap().to_str().unwrap().strip_prefix("efs-").unwrap();
    assert!(suffix.len() == 32 && suffix.bytes().all(|c| c.is_ascii_hexdigit()));
    let verify = |expected: &[u8]| {
        let pin = local::pin(&path).unwrap();
        let stamp = Stamp::of(pin.file()).unwrap();
        assert!(stamp.encrypted && stamp.len == expected.len() as u64);
        let mut data = Vec::new();
        pin.file().take(7).read_to_end(&mut data).unwrap();
        assert!(data == expected);
        let grants = Grants::read(&path).unwrap();
        assert!(grants.users.len() == 2 && grants.users[0] != grants.users[1]);
        (stamp, grants)
    };
    let (old, grants) = verify(b"before");
    let snap = Snapshot::from_source(Source::from_bytes(b"middle".to_vec(), Enc::Utf8), Enc::Utf8);
    let expected = crate::files::FileVersion { stamp: old, digest: Some(crate::memory::sha256(b"before").unwrap()) };
    let interrupted = fail_at(Point::Sync, 112, || save(&snap, &path, Some(expected), true));
    assert!(matches!(interrupted, Err(SaveError::Io(e)) if e.raw_os_error() == Some(112)));
    let (unchanged, previous) = verify(b"before");
    assert!(old == unchanged && grants == previous);
    let saved = save(&snap, &path, Some(expected), true).ok().expect("editor replacement failed");
    let (new, now) = verify(b"middle");
    assert!(saved.stamp == new && old.identity != new.identity);
    assert_eq!(saved.digest, Some(crate::memory::sha256(b"middle").unwrap()));
    assert!(grants == now);
    // The external harness must still be able to read the replacement as
    // both accounts after a real switch followed by a lost reply.
    let last = Snapshot::from_source(Source::from_bytes(b"after".to_vec(), Enc::Utf8), Enc::Utf8);
    let lost = fail_at(Point::AfterRename, 64, || save(&last, &path, Some(saved), true));
    assert!(matches!(lost, Err(SaveError::Unconfirmed(e, _)) if e.raw_os_error() == Some(64)));
    let (last, actual) = verify(b"after");
    assert!(new.identity != last.identity && grants == actual);
}

/// Run by the same harness as the second account, which does not own the file.
#[cfg(feature = "efs-ci")]
#[test]
fn second_account_saves_after_consent() {
    use crate::files::{save_checked, FileVersion, SaveError};
    use crate::protection::Protection;
    use fastedit_core::{Enc, Snapshot, Source};
    use std::path::PathBuf;

    assert!(std::env::var("FASTEDIT_EFS_ISOLATED").is_ok_and(|v| v == "1"));
    let path = PathBuf::from(std::env::var_os("FASTEDIT_EFS_SECOND").expect("fixture not provided"));
    assert!(path.is_absolute() && path.file_name().unwrap() == "sample.txt");
    let grants = Grants::read(&path).unwrap();
    assert_eq!(grants.users.len(), 2);
    let expected = FileVersion::capture(&path, false).unwrap().unwrap();
    let snap = Snapshot::from_source(Source::from_bytes(b"second".to_vec(), Enc::Utf8), Enc::Utf8);
    let save = |owner| {
        let options = crate::files::SaveOptions { owner, ..Default::default() };
        save_checked(&snap, &path, expected, None, &Protection::new(true), options)
    };
    let Err(SaveError::Owner(Some(target), sid)) = save(None) else { panic!("expected owner consent") };
    assert_eq!(target.stamp, expected.stamp);
    assert!(Stamp::of_path(&path).unwrap() == expected.stamp);
    assert!(save(Some(&sid)).is_ok(), "the second account could not save");
    assert_eq!(std::fs::read(&path).unwrap(), b"second");
    assert!(Grants::read(&path).unwrap() == grants);
}

#[test]
fn null_and_unbounded_lists_are_rejected_before_dereferencing() {
    let mut data = [0; 257];
    let mut bad = EFS_HASH_BLOB { pbData: data.as_mut_ptr(), cbData: data.len() as u32 };
    let mut empty = EFS_HASH_BLOB::default();
    let mut certs =
        [std::ptr::null_mut(), &mut empty, &mut bad].map(|p| ENCRYPTION_CERTIFICATE_HASH { pHash: p, ..Default::default() });
    let mut entries = vec![std::ptr::null_mut()];
    entries.extend(certs.iter_mut().map(|c| c as *mut _));
    let check = |n, p| {
        let list = ENCRYPTION_CERTIFICATE_HASH_LIST { nCert_Hash: n, pUsers: p };
        // SAFETY: each call below supplies null or a live array of the
        // declared length, with null or stack-backed nested fields.
        assert!(unsafe { identities(&list) }.is_err());
    };
    check(1, std::ptr::null_mut());
    for entry in &mut entries {
        check(1, entry);
    }
    let mut oversized = vec![std::ptr::null_mut(); 65_537];
    check(oversized.len() as u32, oversized.as_mut_ptr());
}
