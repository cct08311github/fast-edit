use super::*;
use crate::files::{tests::junction, wide};
use crate::session::tests::Area;
use std::fs::{self, File};
use std::os::windows::fs::{symlink_file, MetadataExt};
use windows::core::PCWSTR;

fn sample(path: &Path) -> Stamp {
    fs::write(path, b"original").unwrap();
    Stamp::of_path(path).unwrap()
}

fn rejected(path: &Path, expected: Stamp) {
    let to = path.with_file_name("refused");
    assert!(rename(path, &to, expected).is_err());
    assert!(attribute(path, expected, true).is_err());
    assert!(!to.exists());
    assert!(!fs::metadata(path).unwrap().permissions().readonly());
}

#[test]
fn neither_action_can_change_a_private_file_or_its_name() {
    let area = Area::new();
    let dir = area.0.join("FastEdit").join("copies");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("internal");
    let before = sample(&path);
    crate::files::with_test_data(&area.0, || {
        let error = rename(&path, &dir.join("refused"), before).unwrap_err();
        assert!(error.to_string().contains("私用資料夾"));
        let refusal = attribute(&path, before, true);
        assert!(matches!(refusal, Err(ChangeError::Rejected(e)) if e.to_string().contains("私用資料夾")));
    });
    assert_eq!(Stamp::of_path(&path).unwrap(), before);
    assert!(!fs::metadata(&path).unwrap().permissions().readonly());
    assert_eq!(fs::read(path).unwrap(), b"original");
    assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
}

#[test]
fn renaming_a_readonly_file_never_changes_its_protection_or_contents() {
    let area = Area::new();
    let path = area.0.join("original");
    let to = area.0.join("renamed");
    let stamp = sample(&path);
    attribute(&path, stamp, true).unwrap();
    let held = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&path).unwrap();
    assert!(rename(&path, &to, stamp).is_err());
    assert!(!to.try_exists().unwrap());
    assert!(fs::metadata(&path).unwrap().permissions().readonly());
    drop(held);
    assert_eq!(rename(&path, &to, stamp).unwrap(), stamp);
    assert!(fs::metadata(&to).unwrap().permissions().readonly());
    assert_eq!(fs::read(&to).unwrap(), b"original");
    assert!(!path.try_exists().unwrap());
    attribute(&to, stamp, false).unwrap();
}

#[test]
fn a_rejected_attribute_write_retains_the_native_error_code() {
    let area = Area::new();
    let path = area.0.join("file");
    let before = sample(&path);
    let reader = File::open(&path).unwrap();
    let result: Result<(), ChangeError> = write_attribute(&reader, FILE_ATTRIBUTE_READONLY.0).map_err(Into::into);
    let Err(ChangeError::Rejected(error)) = result else { panic!("attribute change was not refused") };
    assert_eq!(error.raw_os_error(), Some(5));
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(Stamp::of(&reader).unwrap(), before);
    assert!(!reader.metadata().unwrap().permissions().readonly());
}

#[test]
fn renamed_through_the_pinned_device_with_a_live_reader_and_an_alternate_stream() {
    let area = Area::new();
    let from = area.0.join("前.txt");
    let to = area.0.join("改名後😀.txt");
    sample(&from);
    fs::write(area.0.join("前.txt:note"), b"kept").unwrap();
    let reader = File::open(&from).unwrap();
    let before = Stamp::of(&reader).unwrap();
    let after = rename(&from, &to, before).unwrap();
    assert_eq!(before, after);
    assert_eq!(Stamp::of_path(&to).unwrap(), after);
    assert_eq!(Stamp::of(&reader).unwrap(), after);
    assert!(!from.exists());
    assert_eq!(fs::read(&to).unwrap(), b"original");
    assert_eq!(fs::read(area.0.join("改名後😀.txt:note")).unwrap(), b"kept");
}

#[test]
fn existing_files_directories_and_ambiguous_or_escaping_names_are_never_replaced() {
    let area = Area::new();
    let from = area.0.join("original");
    let stamp = sample(&from);
    let other = area.0.join("occupied");
    fs::write(&other, b"keep this").unwrap();
    let dir = area.0.join("child");
    fs::create_dir(&dir).unwrap();
    for p in [&other, &dir] {
        assert!(rename(&from, p, stamp).is_err_and(|e| e.kind() == io::ErrorKind::AlreadyExists));
    }
    for name in ["original", "ORIGINAL", "NUL.txt", "COM¹.log", "new.", "new ", "new:stream", r"child\new", r"child\..\new", "a/b"] {
        let to = area.0.join(name);
        assert!(rename(&from, &to, stamp).is_err_and(|e| e.kind() == io::ErrorKind::InvalidInput), "{name}");
    }
    assert_eq!(fs::read(&other).unwrap(), b"keep this");
    assert_eq!(fs::read(&from).unwrap(), b"original");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
    assert_eq!(fs::read_dir(&area.0).unwrap().count(), 3);
}

#[test]
fn competing_renames_cannot_overwrite_the_winner() {
    let area = Area::new();
    let a = area.0.join("a");
    let b = area.0.join("b");
    let to = area.0.join("winner");
    let sa = sample(&a);
    fs::write(&b, b"second").unwrap();
    let sb = Stamp::of_path(&b).unwrap();
    let start = std::sync::Barrier::new(2);
    let race = |from: &Path, stamp| {
        start.wait();
        rename(from, &to, stamp)
    };
    let (first, second) = std::thread::scope(|scope| {
        let one = scope.spawn(|| race(&a, sa));
        let two = race(&b, sb);
        (one.join().unwrap(), two)
    });
    assert_ne!(first.is_ok(), second.is_ok(), "{first:?} {second:?}");
    let (winner, loser) = if first.is_ok() { (sa, &b) } else { (sb, &a) };
    assert_eq!(Stamp::of_path(&to).unwrap(), winner);
    assert_eq!(fs::read(loser).unwrap(), if first.is_ok() { &b"second"[..] } else { b"original" });
    assert_eq!(fs::read_dir(&area.0).unwrap().count(), 2);
}

#[test]
fn readonly_changes_preserve_other_flags_times_identity_and_contents() {
    let area = Area::new();
    let path = area.0.join("attribute");
    sample(&path);
    for attrs in [FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED | FILE_ATTRIBUTE_ARCHIVE] {
        // SAFETY: the test owns this file and the NUL-terminated name is live for the call.
        unsafe { SetFileAttributesW(PCWSTR(wide(&path).as_ptr()), attrs) }.unwrap();
        let stamp = Stamp::of_path(&path).unwrap();
        let before = fs::metadata(&path).unwrap().file_attributes();
        let mask = !(FILE_ATTRIBUTE_NORMAL | FILE_ATTRIBUTE_READONLY).0;
        for readonly in [true, true, false, false] {
            assert_eq!(attribute(&path, stamp, readonly).unwrap(), stamp);
            let actual = fs::metadata(&path).unwrap();
            assert_eq!(actual.permissions().readonly(), readonly);
            assert_eq!(actual.file_attributes() & mask, before & mask);
            assert_eq!(Stamp::of_path(&path).unwrap(), stamp);
            assert_eq!(fs::read(&path).unwrap(), b"original");
        }
    }
}

#[test]
fn pinning_policy_is_never_stripped_by_an_attribute_request() {
    for policy in [FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED, FILE_ATTRIBUTE_PINNED | FILE_ATTRIBUTE_UNPINNED] {
        for readonly in [false, true] {
            assert!(attribute_flags((policy | FILE_ATTRIBUTE_ARCHIVE).0, readonly).is_err());
        }
    }
    assert_eq!(attribute_flags(FILE_ATTRIBUTE_NORMAL.0, true).unwrap(), FILE_ATTRIBUTE_READONLY.0);
    for observed in [Err(io::Error::other("metadata")), Ok(false)] {
        assert!(matches!(verify_attribute(observed, true), Err(ChangeError::Unconfirmed(_))));
    }
    assert!(verify_attribute(Ok(true), true).is_ok());
}

#[test]
fn readonly_requests_include_only_settable_attributes() {
    let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    for managed in [
        FILE_ATTRIBUTE_ENCRYPTED, FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_INTEGRITY_STREAM, FILE_ATTRIBUTE_NO_SCRUB_DATA,
    ] {
        assert_eq!(readonly_flags((managed | FILE_ATTRIBUTE_READONLY).0, false), FILE_ATTRIBUTE_NORMAL.0);
        assert_eq!(readonly_flags((managed | FILE_ATTRIBUTE_NORMAL).0, true), FILE_ATTRIBUTE_READONLY.0);
        assert_eq!(readonly_flags((managed | keep | FILE_ATTRIBUTE_READONLY).0, false), keep.0);
        assert_eq!(readonly_flags((managed | keep).0, true), (keep | FILE_ATTRIBUTE_READONLY).0);
    }
}

#[test]
fn clearing_readonly_preserves_a_sparse_file_without_the_archive_bit() {
    use windows::Win32::System::IO::DeviceIoControl;

    const FSCTL_SET_SPARSE: u32 = 0x0009_00c4;
    let area = Area::new();
    let path = area.0.join("sparse");
    sample(&path);
    let file = OpenOptions::new().read(true).write(true).open(&path).unwrap();
    let mut returned = 0;
    // SAFETY: the handle is synchronous and live. No input buffer requests
    // sparse storage. The call writes only the returned byte count here.
    unsafe {
        DeviceIoControl(HANDLE(file.as_raw_handle()), FSCTL_SET_SPARSE, None, 0, None, 0, Some(&mut returned), None)
    }.unwrap();
    drop(file);
    // SAFETY: the test owns the file and the terminated name outlives the call.
    unsafe { SetFileAttributesW(PCWSTR(wide(&path).as_ptr()), FILE_ATTRIBUTE_READONLY) }.unwrap();
    let before = fs::metadata(&path).unwrap().file_attributes();
    assert_ne!(before & FILE_ATTRIBUTE_SPARSE_FILE.0, 0);
    assert_ne!(before & FILE_ATTRIBUTE_READONLY.0, 0);
    assert_eq!(before & FILE_ATTRIBUTE_ARCHIVE.0, 0);
    let stamp = Stamp::of_path(&path).unwrap();
    assert_eq!(attribute(&path, stamp, false).unwrap(), stamp);
    let after = fs::metadata(&path).unwrap().file_attributes();
    let check = FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_READONLY;
    assert_eq!(after & check.0, FILE_ATTRIBUTE_SPARSE_FILE.0);
    assert_eq!(Stamp::of_path(&path).unwrap(), stamp);
    assert_eq!(fs::read(&path).unwrap(), b"original");

    // FileBasicInfo cannot give a staged regular file sparse storage.
    let source = fastedit_core::Source::from_bytes(b"replacement".to_vec(), fastedit_core::Enc::Utf8);
    let replacement = fastedit_core::Snapshot::from_source(source, fastedit_core::Enc::Utf8);
    let result = crate::files::save(&replacement, &path, Some(stamp.into()), false);
    assert!(matches!(result, Err(crate::files::SaveError::Io(e)) if e.to_string().contains("稀疏")));
    assert_eq!(Stamp::of_path(&path).unwrap(), stamp);
    assert_eq!(fs::metadata(&path).unwrap().file_attributes(), after);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read_dir(&area.0).unwrap().count(), 1);
}

#[test]
fn stale_unknown_and_replaced_sources_are_rejected_even_at_the_same_size() {
    let area = Area::new();
    let path = area.0.join("source");
    let old = sample(&path);
    for wrong in [
        Stamp { identity: None, ..old },
        Stamp { modified: old.modified ^ 1, ..old },
        Stamp { len: old.len + 1, ..old },
        Stamp { encrypted: !old.encrypted, ..old },
    ] {
        rejected(&path, wrong);
    }
    let moved = area.0.join("prior");
    fs::rename(&path, &moved).unwrap();
    fs::write(&path, b"replaced").unwrap();
    let current = Stamp::of_path(&path).unwrap();
    assert_eq!(old.len, current.len);
    assert_ne!(old.identity, current.identity);
    rejected(&path, Stamp { modified: current.modified, ..old });
    assert_eq!(fs::read(&moved).unwrap(), b"original");
    assert_eq!(fs::read(&path).unwrap(), b"replaced");
}

#[test]
fn neither_operation_follows_junctions_or_changes_multiply_linked_files() {
    let area = Area::new();
    let real = area.0.join("real");
    let link = area.0.join("linked");
    fs::create_dir(&real).unwrap();
    let path = real.join("sample");
    let stamp = sample(&path);
    junction(&link, &real);
    rejected(&link.join("sample"), stamp);
    assert!(rename(&path, &link.join("other"), stamp).is_err());
    fs::remove_dir(&link).unwrap();
    let alias = real.join("alias");
    fs::hard_link(&path, &alias).unwrap();
    let linked = Stamp::of_path(&path).unwrap();
    rejected(&path, linked);
    rejected(&alias, linked);
    assert_eq!(fs::read(&path).unwrap(), b"original");
    assert_eq!(fs::read(&alias).unwrap(), b"original");
}

#[test]
fn a_file_symlink_and_a_dangling_destination_are_preserved() {
    let area = Area::new();
    let path = area.0.join("original");
    let link = area.0.join("link");
    let missing = area.0.join("missing");
    let dangling = area.0.join("dangling");
    let stamp = sample(&path);
    symlink_file(&path, &link).unwrap();
    symlink_file(&missing, &dangling).unwrap();
    rejected(&link, stamp);
    assert!(rename(&path, &dangling, stamp).is_err());
    assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(fs::symlink_metadata(&dangling).unwrap().is_symlink());
    assert!(!missing.exists());
    assert_eq!(fs::read(&path).unwrap(), b"original");
}

#[test]
fn an_active_writer_or_a_parent_swap_cannot_race_a_change() {
    let area = Area::new();
    let dir = area.0.join("dir");
    fs::create_dir(&dir).unwrap();
    let path = dir.join("source");
    let stamp = sample(&path);
    let writer = OpenOptions::new().write(true).open(&path).unwrap();
    rejected(&path, stamp);
    drop(writer);
    for access in [DELETE, FILE_WRITE_ATTRIBUTES] {
        let (held, _) = checked(&path, stamp, access).unwrap();
        assert!(fs::rename(&path, dir.join("other")).is_err());
        assert!(fs::rename(&dir, area.0.join("swapped")).is_err());
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        drop(held);
    }
    assert_eq!(fs::read(&path).unwrap(), b"original");
}
