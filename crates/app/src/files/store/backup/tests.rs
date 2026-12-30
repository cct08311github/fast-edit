use super::*;
use crate::files::{store::SLOTS, tests::IGNORE_ENCRYPTION, unique, wide};
use fastedit_core::{Access, Document, EditKind};
use std::fs::OpenOptions;
use windows::core::PCWSTR;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let target = crate::session::tests::test_root();
        let root = target.join(format!("backup-{}", unique()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn store(&self) -> Store {
        Store::at(self.0.clone()).unwrap()
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn path(s: &Store, k: Key) -> PathBuf {
    s.folder.path.join(FOLDER).join(k.name())
}

fn assert_only_file(expected: &Path) {
    let mut files = fs::read_dir(expected.parent().unwrap()).unwrap();
    assert_eq!(files.next().unwrap().unwrap().path(), expected);
    assert!(files.next().is_none());
}

fn session(saved: Saved) -> Session {
    let tab = Entry { enc: Some(Enc::Utf8), backup: Some(saved.id), ..Entry::default() };
    Session { tabs: vec![tab], ..Session::default() }
}

fn save(s: &Store, bytes: &[u8], encrypted: bool) -> io::Result<Saved> {
    let src = Source::from_bytes(bytes.to_vec(), Enc::Utf8);
    s.write_backup(&Snapshot::from_source(src.clone(), Enc::Utf8), &src, encrypted, None)
}

fn read(s: &Store, id: Id, encrypted: bool) -> io::Result<Recovered> {
    s.read_backup(id, Enc::Utf8, encrypted, &AtomicBool::new(false), Arc::new(|| {}))
}

#[test]
fn draft_sizes_must_include_the_checksum_and_fit_the_codec_limit() {
    for bytes in [0, 1, 2, 3, backup::MAX_BYTES + 1, u64::MAX] {
        assert!(!draft_size_is_valid(bytes));
    }
    for bytes in [4, 5, backup::MAX_BYTES - 1, backup::MAX_BYTES] {
        assert!(draft_size_is_valid(bytes));
    }
}

#[test]
fn a_full_draft_survives_reopening_and_detects_damage() {
    let b = Sandbox::new();
    let mut s = b.store();
    s.clean_backups().unwrap();
    assert!(read(&s, [0; 16], false).is_err());
    assert!(!s.folder.path.join(FOLDER).exists());
    let bytes = b"one\r\ntwo\xff\0";
    let saved = save(&s, bytes, false).unwrap();
    assert!(saved.base.is_none());
    s.write_session(&session(saved)).unwrap();
    drop(s);

    let mut s = b.store();
    assert_eq!(s.load().session, session(saved));
    let draft = read(&s, saved.id, false).unwrap();
    assert_eq!(draft.saved, saved);
    assert!(draft.source.in_memory());
    assert_eq!(draft.snap.read(0, draft.snap.len(), Access::Block).unwrap(), bytes);
    assert!(s.read_backup(saved.id, Enc::Big5, false, &AtomicBool::new(false), Arc::new(|| {})).is_err());
    assert!(s
        .read_backup(saved.id, Enc::Utf8, false, &AtomicBool::new(true), Arc::new(|| {}))
        .is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));

    let p = path(&s, Key::Draft(saved.id));
    let original = fs::read(&p).unwrap();
    let other = [3; 16];
    fs::write(path(&s, Key::Draft(other)), &original).unwrap();
    assert!(read(&s, other, false).is_err());
    for offset in (0..HEADER).chain([HEADER, original.len() - 1]) {
        let mut bad = original.clone();
        bad[offset] ^= 1;
        fs::write(&p, bad).unwrap();
        assert!(read(&s, saved.id, false).is_err(), "offset {offset}");
    }
    for n in [0, HEADER - 1, original.len() - 1] {
        fs::write(&p, &original[..n]).unwrap();
        assert!(read(&s, saved.id, false).is_err());
    }
    fs::write(&p, [&original[..], b"trailing"].concat()).unwrap();
    assert!(read(&s, saved.id, false).is_err());
}

#[test]
fn a_lost_draft_reply_preserves_both_the_published_draft_and_the_previous_receipt() {
    lost_draft_reply(false);
    lost_draft_reply(true);
}

fn lost_draft_reply(alternate: bool) {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut s = b.store();
    if alternate {
        crate::files::store::tests::alternate_case(&mut s.folder.expected);
    }
    let old = save(&s, b"first", false).unwrap();
    s.write_session(&session(old)).unwrap();
    let dir = s.folder.path.join(FOLDER);
    let old_path = path(&s, Key::Draft(old.id));
    let before = fs::read(&old_path).unwrap();
    let bytes = b"second\xff\r\n\0";
    for point in [Point::Sync, Point::BeforeRename] {
        let result = fail_at(point, 112, || save(&s, bytes, false));
        assert!(result.is_err_and(|e| e.raw_os_error() == Some(112)));
        assert_only_file(&old_path);
        assert_eq!(fs::read(&old_path).unwrap(), before);
    }
    let expired = save(&s, b"retired", false).unwrap();
    let source = Source::from_bytes(bytes.to_vec(), Enc::Utf8);
    let snap = Snapshot::from_source(source.clone(), Enc::Utf8);
    let mut staged = BatchFiles::default();
    let result = fail_at(Point::AfterRename, 64, || s.stage_backup(&snap, &source, false, None, &mut staged));
    assert!(result.is_err_and(|e| e.raw_os_error() == Some(64)));
    assert_eq!(staged.attempted.len(), 1);
    let attempted = *staged.attempted.iter().next().unwrap();
    assert!(staged.created.contains(&attempted));
    s.clean_except(staged).unwrap();
    assert!(!path(&s, Key::Draft(expired.id)).try_exists().unwrap());
    drop(s);
    let mut s = b.store();
    let loaded = s.load();
    assert!(loaded.warning.is_empty());
    assert_eq!(loaded.session, session(old));
    assert_eq!(fs::read(&old_path).unwrap(), before);
    let mut files = fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p != &old_path);
    let new = files.next().unwrap();
    assert!(files.next().is_none());
    let Some(Key::Draft(id)) = Key::parse(new.file_name().unwrap().to_str().unwrap()) else { panic!() };
    assert!(Key::Draft(id) == attempted);
    let draft = read(&s, id, false).unwrap();
    assert_eq!(draft.snap.read(0, draft.snap.len(), Access::Block).unwrap(), bytes);
    assert_ne!(draft.saved.id, old.id);
    drop(draft);
    s.clean_backups().unwrap();
    assert!(!new.try_exists().unwrap());
    assert_only_file(&old_path);
    assert_eq!(fs::read(&old_path).unwrap(), before);
}

#[test]
fn cleanup_waits_until_the_unacknowledged_generation_has_been_loaded() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut s = b.store();
    let old = save(&s, b"old", false).unwrap();
    s.write_session(&session(old)).unwrap();
    let current = save(&s, b"current", false).unwrap();
    let orphan = save(&s, b"unused", false).unwrap();
    let paths = [old, current, orphan].map(|r| path(&s, Key::Draft(r.id)));
    let contents = || paths.each_ref().map(|p| fs::read(p).unwrap());
    let before = contents();
    let lost = fail_at(Point::AfterRename, 64, || s.write_session(&session(current)));
    assert!(lost.is_err_and(|e| e.raw_os_error() == Some(64)));
    let stale = |e: io::Error| e.to_string().contains("無法核對目前工作階段");
    assert!(s.clean_backups().is_err_and(stale));
    let batch = BatchFiles { reused: HashSet::from([Key::Draft(old.id)]), ..Default::default() };
    assert!(s.clean_except(batch).is_err_and(stale));
    assert_eq!(contents(), before);
    let loaded = s.load();
    assert!(loaded.warning.is_empty());
    assert_eq!(loaded.session, session(current));
    s.clean_backups().unwrap();
    assert_eq!(fs::read(&paths[0]).unwrap(), before[0]);
    assert_eq!(fs::read(&paths[1]).unwrap(), before[1]);
    assert!(!paths[2].try_exists().unwrap());
}

#[test]
fn partial_writes_and_name_collisions_never_replace_the_published_draft() {
    let b = Sandbox::new();
    let mut s = b.store();
    let old = save(&s, b"first", false).unwrap();
    s.write_session(&session(old)).unwrap();
    let dir = Backups::at(&s, false).unwrap();
    let old_path = path(&s, Key::Draft(old.id));
    let before = fs::read(&old_path).unwrap();
    let result = dir.publish(Key::Draft(new_id().unwrap()), false, |file, _| {
        file.write_all(b"partial")?;
        Err::<(), _>(io::ErrorKind::StorageFull.into())
    });
    assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::StorageFull));
    assert!(dir.publish(Key::Draft(old.id), false, |file, _| file.write_all(b"collision")).is_err());
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 1);
    let mut alternate = Backups::at(&s, false).unwrap();
    crate::files::store::tests::alternate_case(&mut alternate.expected);
    let collision = alternate.publish(Key::Draft(old.id), false, |file, _| file.write_all(b"other"));
    assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_only_file(&old_path);
    assert_eq!(fs::read(&old_path).unwrap(), before);
    let src = b.0.join("truncated");
    let file = File::create_new(&src).unwrap();
    file.set_len(17).unwrap();
    let source = Source::from_file(&src, file, SMALL_FILE + 1, Arc::new(|| {}));
    let snap = Snapshot::from_source(source.clone(), Enc::Utf8);
    assert!(s.write_backup(&snap, &source, false, None).is_err());
    assert_eq!(fs::read(&old_path).unwrap(), before);
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 1);
    assert_eq!(s.load().session, session(old));
}

#[test]
fn cleanup_requires_both_generations_and_a_valid_header_for_each_reference() {
    let b = Sandbox::new();
    let mut s = b.store();
    let old = save(&s, b"old", false).unwrap();
    let current = save(&s, b"new", false).unwrap();
    let extra = save(&s, b"orphan", false).unwrap();
    let extra_path = path(&s, Key::Draft(extra.id));
    assert!(s.clean_backups().is_err());
    s.write_session(&session(old)).unwrap();
    s.write_session(&session(current)).unwrap();
    let slot = s.folder.path.join(SLOTS[0]);
    let held = OpenOptions::new().read(true).share_mode(0).open(&slot).unwrap();
    assert!(s.clean_backups().is_err());
    drop(held);
    let moved = b.0.join("offline");
    fs::rename(&slot, &moved).unwrap();
    assert!(s.clean_backups().is_err());
    fs::rename(&moved, &slot).unwrap();
    let old_path = path(&s, Key::Draft(old.id));
    let bytes = fs::read(&old_path).unwrap();
    fs::write(&old_path, b"broken").unwrap();
    assert!(s.clean_backups().is_err());
    fs::write(&old_path, &bytes).unwrap();
    assert!(extra_path.exists());
    s.clean_backups().unwrap();
    assert!(old_path.exists() && path(&s, Key::Draft(current.id)).exists());
    assert!(!extra_path.exists());

    let extra = save(&s, b"not published", false).unwrap();
    fs::write(&slot, b"damaged").unwrap();
    assert!(s.clean_backups().is_err());
    s.write_session(&Session::default()).unwrap();
    s.clean_backups().unwrap(); // An unreadable .bad file keeps what was there.
    assert!(path(&s, Key::Draft(extra.id)).exists());
    assert!(path(&s, Key::Draft(current.id)).exists());
    assert_eq!(fs::read(&old_path).unwrap(), bytes);
}

#[test]
fn cleanup_leaves_open_and_unidentified_files_alone() {
    let b = Sandbox::new();
    let mut s = b.store();
    let orphan = save(&s, b"pending", false).unwrap();
    let p = path(&s, Key::Draft(orphan.id));
    let dir = p.parent().unwrap();
    let unknown = dir.join("notes.draft");
    let lookalike = path(&s, Key::Draft(new_id().unwrap()));
    let wrong_id = path(&s, Key::Copy(new_id().unwrap()));
    for f in [&unknown, &lookalike, &wrong_id] {
        fs::write(f, b"not a FastEdit file").unwrap();
    }
    s.write_session(&Session::default()).unwrap();
    let held = File::open(&p).unwrap();
    s.clean_backups().unwrap();
    assert!(p.exists());
    drop(held);
    s.clean_backups().unwrap();
    assert!(!p.exists());
    for f in [unknown, lookalike, wrong_id] {
        assert_eq!(fs::read(f).unwrap(), b"not a FastEdit file");
    }
}

#[test]
fn a_link_cannot_redirect_reads_publication_or_collection() {
    let b = Sandbox::new();
    let mut s = b.store();
    let outside = b.0.join("outside");
    fs::create_dir(&outside).unwrap();
    let dir = s.folder.path.join(FOLDER);
    let id = new_id().unwrap();
    let other = outside.join(Key::Draft(id).name());
    fs::write(&other, b"external").unwrap();
    crate::files::tests::junction(&dir, &outside);
    s.write_session(&Session::default()).unwrap();
    assert!(save(&s, b"draft", false).is_err());
    assert!(s.clean_backups().is_err());
    assert!(s.left_backups().is_err());
    assert!(!s.cannot_encrypt(&io::ErrorKind::PermissionDenied.into()));
    assert!(read(&s, id, false).is_err());
    assert_eq!(fs::read(&other).unwrap(), b"external");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    fs::remove_dir(&dir).unwrap();

    let saved = save(&s, b"draft", false).unwrap();
    let pinned = Backups::at(&s, false).unwrap();
    assert!(fs::rename(&pinned.path, b.0.join("moved")).is_err());
    let p = path(&s, Key::Draft(saved.id));
    let alias = b.0.join("alias");
    fs::hard_link(&p, &alias).unwrap();
    assert!(read(&s, saved.id, false).is_err());
    assert!(s.clean_backups().is_err());
    assert_eq!(fs::read(&p).unwrap(), fs::read(&alias).unwrap());
}

#[test]
fn no_downgrade_when_encryption_is_ignored_or_requested_late() {
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let ignored = crate::files::tests::scoped(&IGNORE_ENCRYPTION, true);
    let plain = save(&s, b"ordinary", false).unwrap();
    assert!(!plain.encrypted);
    assert!(read(&s, plain.id, true).is_err());
    assert!(s.check_backup(plain, Enc::Utf8, true).is_err());
    let src = Source::from_bytes(b"ordinary".to_vec(), Enc::Utf8);
    let (base, held) = dir.save_base(&src, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    assert!(dir.open_base(base, true).is_err());
    let draft = save(&s, b"must not be written", true);
    let copy = dir.save_base(&src, true, Some(base), &mut BatchFiles::default());
    let probed: io::Result<()> = dir
        .publish(Key::Draft(new_id().unwrap()), true, |_, _| panic!("must verify EFS before passing the handle to the writer"));
    drop(ignored);
    assert!(draft.is_err() && copy.is_err() && probed.is_err());
    assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 2);
    assert!(read(&s, plain.id, false).is_ok());
}

#[test]
fn efs_protects_both_objects_or_refuses_both_writes() {
    let b = Sandbox::new();
    let probe = b.0.join("probe");
    File::create_new(&probe).unwrap();
    // SAFETY: the synthetic file name is NUL terminated for the duration of the call.
    let available =
        unsafe { EncryptFileW(PCWSTR(wide(&probe).as_ptr())) }.is_ok() && is_encrypted(&fs::metadata(&probe).unwrap());
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let src = Source::from_bytes(b"protected".to_vec(), Enc::Utf8);
    let (plain, held) = dir.save_base(&src, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    let copy = dir.save_base(&src, true, Some(plain), &mut BatchFiles::default());
    let draft = save(&s, b"protected", true);
    match (copy, draft) {
        (Err(_), Err(_)) if !available => {
            // No EFS is a required failure path: only the initial copy may remain.
            assert!(!plain.stamp.unwrap().encrypted);
            assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 1);
            assert!(path(&s, Key::Copy(plain.id)).exists());
            let _ = writeln!(io::stderr(), "EFS unavailable, verified refusal and no plaintext fallback");
        }
        (Ok((base, held)), Ok(saved)) => {
            assert!(is_encrypted(&held.metadata().unwrap()));
            if !plain.stamp.unwrap().encrypted {
                assert_ne!(base.id, plain.id);
            }
            assert!(saved.encrypted && is_encrypted(&fs::metadata(path(&s, Key::Draft(saved.id))).unwrap()));
            // A previously plain draft can refer to a copy encrypted later.
            // Opening that copy must raise the protection of the recovery.
            let mut prior = Saved {
                base: Some(Base { stamp: None, ..base }),
                encrypted: false,
                ..saved
            };
            let recovered = dir.checked_base(&mut prior, &AtomicBool::new(false), Arc::new(|| {})).unwrap().unwrap();
            assert_eq!(recovered.len(), src.len());
            assert!(!prior.encrypted && prior.requires_encryption() && prior.base.unwrap().stamp.unwrap().encrypted);
            for requested in [false, true] {
                let got = read(&s, saved.id, requested).unwrap();
                assert!(got.saved.encrypted);
                assert_eq!(got.snap.read(0, got.snap.len(), Access::Block).unwrap(), b"protected");
            }
            let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
            // Even a smaller revision still inherits the source's known protection.
            assert!(s.write_backup(&snap, &src, false, Some(base)).unwrap().encrypted);
        }
        (copy, draft) => panic!("EFS available={available}, copy={:?}, draft={:?}", copy.err(), draft.err()),
    }
}

#[test]
fn an_unconfirmed_base_survives_only_its_own_cleanup_pass() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut s = b.store();
    s.write_session(&Session::default()).unwrap();
    let mut staged = BatchFiles::default();
    let src = Source::from_bytes(b"example".to_vec(), Enc::Utf8);
    let dir = Backups::at(&s, true).unwrap();
    for point in [Point::Sync, Point::BeforeRename] {
        let mut attempted = BatchFiles::default();
        let result = fail_at(point, 112, || dir.save_base(&src, false, None, &mut attempted));
        assert!(result.is_err_and(|e| e.raw_os_error() == Some(112)));
        // Keep the attempted name until this batch finishes, never a receipt.
        assert_eq!(attempted.attempted.len(), 1);
        assert!(matches!(attempted.attempted.iter().next(), Some(Key::Copy(_))));
        assert!(attempted.created.is_empty());
        assert_eq!(fs::read_dir(&dir.path).unwrap().count(), 0);
    }
    let result = fail_at(Point::AfterRename, 64, || dir.save_base(&src, false, None, &mut staged));
    assert!(result.is_err_and(|e| e.raw_os_error() == Some(64)));
    let mut entries = fs::read_dir(&dir.path).unwrap();
    let p = entries.next().unwrap().unwrap().path();
    assert!(entries.next().is_none());
    let attempted = Key::parse(p.file_name().unwrap().to_str().unwrap()).unwrap();
    assert!(matches!(attempted, Key::Copy(_)));
    assert!(staged.attempted == HashSet::from([attempted]));
    assert!(staged.created.contains(&attempted));
    let (expired, held) = dir.save_base(&src, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    drop(dir);
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    let other = s.stage_backup(&snap, &src, false, None, &mut staged).unwrap();
    s.clean_except(staged).unwrap();
    assert!(!path(&s, Key::Copy(expired.id)).try_exists().unwrap());
    assert_eq!(read(&s, other.id, false).unwrap().saved, other);
    let bytes = fs::read(&p).unwrap();
    assert_eq!(bytes.len(), 7 + HEADER);
    assert_eq!(&bytes[..7], b"example");
    s.clean_backups().unwrap();
    assert!(!p.try_exists().unwrap());
    assert!(!path(&s, Key::Draft(other.id)).try_exists().unwrap());
    assert_eq!(fs::read_dir(p.parent().unwrap()).unwrap().count(), 0);
}

#[test]
fn a_replaced_base_is_never_trusted_for_reuse() {
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let src = Source::from_bytes(b"test bytes".to_vec(), Enc::Utf8);
    let (base, held) = dir.save_base(&src, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    let p = path(&s, Key::Copy(base.id));
    let moved = b.0.join("moved");
    fs::rename(&p, &moved).unwrap();
    fs::copy(&moved, &p).unwrap(); // Valid footer and data, different identity.
    let (fresh, _) = dir.save_base(&src, false, Some(base), &mut BatchFiles::default()).unwrap();
    assert_ne!(base.id, fresh.id);
    let old_name = p.with_extension("base.part");
    fs::rename(&p, &old_name).unwrap();
    drop(dir);
    let mut s = s;
    s.write_session(&Session::default()).unwrap();
    s.clean_backups().unwrap();
    assert!(!old_name.exists() && !path(&s, Key::Copy(fresh.id)).exists());
    assert!(moved.exists());
}

#[test]
fn checking_remaining_files_or_efs_does_not_create_the_backup_directory() {
    let b = Sandbox::new();
    let s = b.store();
    let root = s.folder.path.join(FOLDER);
    assert_eq!(s.left_backups().unwrap(), Remaining { folder: root.clone(), ..Default::default() });
    let _ = s.cannot_encrypt(&io::ErrorKind::PermissionDenied.into());
    assert!(!root.try_exists().unwrap());
    assert!(check_count(32_767).is_ok());
    assert!(check_count(32_768).is_err());
}

#[test]
fn an_unfinished_part_does_not_pin_unrelated_copies() {
    let b = Sandbox::new();
    let mut s = b.store();
    s.write_session(&Session::default()).unwrap();
    let dir = Backups::at(&s, true).unwrap();
    let source = Source::from_bytes(b"copy".to_vec(), Enc::Utf8);
    let (base, held) = dir.save_base(&source, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    let copy = path(&s, Key::Copy(base.id));
    assert_eq!(s.left_backups().unwrap(), Remaining { copies: 1, folder: dir.path.clone(), ..Default::default() });
    let part = dir.path.join(format!("{}.part", Key::Draft(new_id().unwrap()).name()));
    fs::write(&part, [0; HEADER]).unwrap();
    let unfinished = dir.path.join(format!("{}.part", Key::Copy(new_id().unwrap()).name()));
    File::create_new(&unfinished).unwrap().set_len(HEADER as u64 + source.len()).unwrap();
    s.clean_backups().unwrap();
    assert!(!copy.try_exists().unwrap());
    assert_eq!(fs::read(&part).unwrap(), [0; HEADER]);
    assert_eq!(fs::read(&unfinished).unwrap(), [0; HEADER + 4]);
    assert_eq!(s.left_backups().unwrap(), Remaining { parts: 2, folder: dir.path.clone(), ..Default::default() });
}

#[test]
fn partial_lists_do_not_retire_copies_or_stop_reclaiming_known_orphans() {
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let source = Source::from_bytes(b"copy".to_vec(), Enc::Utf8);
    let (base, held) = dir.save_base(&source, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    let copy = Key::Copy(base.id);
    let before = fs::read(path(&s, copy)).unwrap();
    let live = Key::Draft(save(&s, b"saved", false).unwrap().id);
    for overflow in [false, true] {
        let first = Key::Draft(save(&s, b"old", false).unwrap().id);
        let last = Key::Draft(save(&s, b"another", false).unwrap().id);
        let names = [copy, live, first].into_iter().map(|k| Ok(k.name().into()))
            .chain((0..if overflow { 32_768u128 } else { 1 }).map(|i| {
                if overflow {
                    Ok(Key::Copy(i.to_le_bytes()).name().into())
                } else {
                    Err(io::Error::from_raw_os_error(5))
                }
            }))
            .chain([Ok(last.name().into())]);
        let error = dir.collect_names(names, &HashSet::from([live]), true, &mut HashSet::new(), true).unwrap_err();
        if overflow {
            assert!(error.to_string().contains("過多"));
        } else {
            assert_eq!(error.raw_os_error(), Some(5));
        }
        for key in [first, last] {
            assert!(!path(&s, key).try_exists().unwrap());
        }
        assert!(path(&s, live).try_exists().unwrap());
        assert_eq!(fs::read(path(&s, copy)).unwrap(), before);
    }
    dir.collect(&HashSet::from([live]), true, &mut HashSet::new(), true).unwrap();
    assert!(!path(&s, copy).try_exists().unwrap());
}

#[test]
fn a_failed_exclusive_open_preserves_the_copy_and_does_not_block_other_drafts() {
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let (base, held) = dir.save_base(
        &Source::from_bytes(b"base".to_vec(), Enc::Utf8), false, None, &mut BatchFiles::default(),
    ).unwrap();
    drop(held);
    let copy = Key::Copy(base.id);
    let linked = Key::Draft(save(&s, b"keep", false).unwrap().id);
    let orphan = Key::Draft(save(&s, b"old", false).unwrap().id);
    fs::hard_link(path(&s, linked), b.0.join("alias")).unwrap();
    let names = [copy, linked, orphan].into_iter().map(|k| Ok(k.name().into()));
    assert!(dir.collect_names(names, &HashSet::new(), true, &mut HashSet::new(), true).is_err());
    assert!(path(&s, linked).try_exists().unwrap());
    assert!(path(&s, copy).try_exists().unwrap());
    assert!(!path(&s, orphan).try_exists().unwrap());
}

#[test]
fn an_uncertain_draft_keeps_its_batch_copy_even_if_no_draft_was_observed() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let src = Source::from_bytes(b"source".to_vec(), Enc::Utf8);
    let mut batch = BatchFiles::default();
    let (base, held) = dir.save_base(&src, false, None, &mut batch).unwrap();
    drop(held);
    let copy = path(&s, Key::Copy(base.id));
    let before = fs::read(&copy).unwrap();
    assert!(batch.created.contains(&Key::Copy(base.id)));
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    let _missing = crate::files::tests::scoped(&NAME_UNAVAILABLE, true);
    let reply = fail_at(Point::AfterRename, 64, || s.stage_backup(&snap, &src, false, None, &mut batch));
    assert!(reply.is_err_and(|e| e.raw_os_error() == Some(64)));
    assert!(batch.uncertain_draft && !NAME_UNAVAILABLE.get());
    assert!(batch.created.iter().all(|k| matches!(k, Key::Copy(_))));
    s.discard(batch);
    assert_eq!(s.left_backups().unwrap().drafts, 1);
    assert_eq!(fs::read(&copy).unwrap(), before);
}

#[test]
fn removing_a_part_does_not_forget_a_busy_final_draft_with_the_same_key() {
    let b = Sandbox::new();
    let mut s = b.store();
    set_aside(&s, "session.0.first.bad", b"broken");
    s.load();
    s.write_session(&Session::default()).unwrap();
    let draft = save(&s, b"still in use", false).unwrap();
    let key = Key::Draft(draft.id);
    let final_name = path(&s, key);
    let part = final_name.with_extension("draft.part");
    fs::copy(&final_name, &part).unwrap();
    let busy = OpenOptions::new().read(true).share_mode(0).open(&final_name).unwrap();
    s.clean_backups().unwrap();
    assert!(!part.try_exists().unwrap());
    assert!(s.since.borrow().fresh.contains(&key));
    drop(busy);
    assert_eq!(read(&s, draft.id, false).unwrap().saved, draft);
    s.clean_backups().unwrap();
    assert!(!final_name.try_exists().unwrap());
    assert!(!s.since.borrow().fresh.contains(&key));
}

#[test]
fn discarding_waits_for_busy_drafts_and_never_removes_a_reused_copy() {
    let b = Sandbox::new();
    let s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let src = Source::from_bytes(b"source".to_vec(), Enc::Utf8);
    let mut batch = BatchFiles::default();
    let (base, held) = dir.save_base(&src, false, None, &mut batch).unwrap();
    drop(held);
    let copy = path(&s, Key::Copy(base.id));
    let mut reused = BatchFiles::default();
    let (other, held) = dir.save_base(&src, false, Some(base), &mut reused).unwrap();
    drop(held);
    assert_eq!(other, base);
    s.discard(reused);
    assert!(copy.try_exists().unwrap());
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    let draft = s.stage_backup(&snap, &src, false, None, &mut batch).unwrap();
    let draft_path = path(&s, Key::Draft(draft.id));
    let locked = OpenOptions::new().read(true).share_mode(0).open(&draft_path).unwrap();
    s.discard(batch);
    drop(locked);
    assert!(copy.try_exists().unwrap());
    assert_eq!(read(&s, draft.id, false).unwrap().saved, draft);
}

#[test]
fn a_cancelled_read_stops_before_opening_an_absent_backup() {
    let b = Sandbox::new();
    let s = b.store();
    let read = s.read_backup([9; 16], Enc::Utf8, false, &AtomicBool::new(true), Arc::new(|| panic!("page request")));
    assert!(read.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert!(!s.folder.path.join(FOLDER).try_exists().unwrap());
}

#[test]
fn a_large_draft_shares_one_checked_copy_without_exposing_the_footer() {
    let b = Sandbox::new();
    let mut s = b.store();
    let p = b.0.join("original");
    let len = SMALL_FILE + 21;
    let mut file = File::create_new(&p).unwrap();
    file.set_len(len).unwrap();
    file.write_all(b"ab\n").unwrap();
    file.seek(SeekFrom::End(-5)).unwrap();
    file.write_all(b"tail\n").unwrap();
    let src = Source::from_file(&p, file, len, Arc::new(|| {}));
    assert!(src.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    doc.edit(1, 2, b"draft", 0, EditKind::Single);
    // The base may land even before the first draft can be attempted.
    use crate::files::interruption::{fail_at, Point};
    let mut attempt = BatchFiles::default();
    let cancel = AtomicBool::new(false);
    let _scan = crate::files::tests::scoped(&CANCEL_SCAN, true);
    let stopped = s.stage_backup_while(doc.snapshot(), &src, false, None, &mut attempt, &cancel);
    assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert!(cancel.load(Ordering::Relaxed) && attempt.created.is_empty());
    assert_eq!(fs::read_dir(s.folder.path.join(FOLDER)).unwrap().count(), 0);
    let mut before_start = BatchFiles::default();
    let stopped = s.stage_backup_while(doc.snapshot(), &src, false, None, &mut before_start, &cancel);
    assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert!(before_start.attempted.is_empty());
    cancel.store(false, Ordering::Relaxed);
    let lost = fail_at(Point::AfterRename, 64, || s.stage_backup(doc.snapshot(), &src, false, None, &mut attempt));
    assert!(lost.is_err_and(|e| e.raw_os_error() == Some(64)));
    let made = *attempt.created.first().unwrap();
    assert!(matches!(made, Key::Copy(_)));
    assert!(s.since.borrow().fresh.contains(&made));
    s.discard(attempt);
    assert!(!path(&s, made).try_exists().unwrap());
    assert!(!s.since.borrow().fresh.contains(&made));
    let a = s.write_backup(doc.snapshot(), &src, false, None).unwrap();
    let base = a.base.unwrap();
    let copy_path = path(&s, Key::Copy(base.id));
    assert_eq!(fs::metadata(&copy_path).unwrap().len(), len + HEADER as u64);
    s.write_session(&session(a)).unwrap();
    doc.edit(0, 1, b"x\n", 0, EditKind::Single);
    let z = s.write_backup(doc.snapshot(), &src, false, a.base).unwrap();
    assert_eq!(z.base, a.base);
    assert_ne!(z.id, a.id);
    assert!(fs::metadata(path(&s, Key::Draft(z.id))).unwrap().len() < 1024);
    s.write_session(&session(z)).unwrap();
    drop(doc);
    drop(src);
    fs::remove_file(&p).unwrap();
    s.clean_backups().unwrap();
    assert!(copy_path.exists() && path(&s, Key::Draft(a.id)).exists());

    CANCEL_SCAN.set(true);
    let stopped = s.check_backup_while(z, Enc::Utf8, false, &cancel);
    assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert!(cancel.load(Ordering::Relaxed));
    assert!(s.check_backup_while(a, Enc::Utf8, false, &cancel).is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert_eq!(s.generations().unwrap().len(), 2);
    let original_slots = SLOTS.map(|name| fs::read(s.folder.path.join(name)).unwrap());
    let mut next = session(z);
    next.tabs[0].caret = 1;
    let cancelled = Arc::new(AtomicBool::new(false));
    let mut unchecked = Unverified::default();
    unchecked.track(z.id, &cancelled);
    CANCEL_SCAN.set(true);
    assert!(s.write_checked(&next, &unchecked).is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
    assert!(cancelled.load(Ordering::Relaxed) && !s.unsure());
    assert!(s.archived().unwrap().is_empty());
    assert_eq!(SLOTS.map(|name| fs::read(s.folder.path.join(name)).unwrap()), original_slots);
    assert_eq!(s.left_backups().unwrap().drafts, 2);
    let got = read(&s, z.id, false).unwrap();
    assert_eq!(got.saved, z);
    s.check_backup(z, Enc::Utf8, false).unwrap();
    assert_eq!(got.source.len(), len);
    assert_eq!(got.source.index().unwrap().total, 2);
    assert!(!got.source.in_memory());
    assert_eq!(got.snap.newlines(), Some(3));
    assert_eq!(got.snap.read(0, 8, Access::Block).unwrap(), b"x\ndraft\n");
    assert_eq!(got.source.chunk(len - 5, Access::Block).as_deref(), Some(b"tail\n".as_slice()));
    assert!(got.source.read_at(len - 1, &mut [0; 2]).is_err_and(|e| e.kind() == io::ErrorKind::UnexpectedEof));
    assert!(OpenOptions::new().write(true).open(&copy_path).is_err());
    drop(got);

    // Same size and an intact trailer cannot hide damage in the middle.
    let change = |byte| {
        let mut f = OpenOptions::new().write(true).open(&copy_path).unwrap();
        f.seek(SeekFrom::Start(len / 2)).unwrap();
        f.write_all(&[byte]).unwrap();
    };
    change(1);
    assert!(s.check_backup(z, Enc::Utf8, false).is_err());
    assert!(read(&s, z.id, false).is_err());
    change(0);
    let got = read(&s, z.id, false).unwrap();
    s.write_session(&Session::default()).unwrap();
    s.clean_backups().unwrap();
    assert!(!path(&s, Key::Draft(a.id)).exists());
    assert!(path(&s, Key::Draft(z.id)).exists() && copy_path.exists());
    let rotated = Session { recent: vec![r"C:\test\next.txt".into()], ..Session::default() };
    s.write_session(&rotated).unwrap();
    s.clean_backups().unwrap();
    assert!(!path(&s, Key::Draft(z.id)).exists());
    assert!(copy_path.exists()); // Still held by the recovered source.
    drop(got);
    s.clean_backups().unwrap();
    assert!(!copy_path.exists());
}

#[test]
fn a_receipt_cannot_be_satisfied_by_another_valid_payload() {
    let b = Sandbox::new();
    let s = b.store();
    let saved = save(&s, b"first", false).unwrap();
    let second = save(&s, b"other", false).unwrap();
    s.check_backup(saved, Enc::Utf8, false).unwrap();
    assert!(s.check_backup(saved, Enc::Big5, false).is_err());

    let p = path(&s, Key::Draft(saved.id));
    let when = fs::metadata(&p).unwrap().modified().unwrap();
    let other = fs::read(path(&s, Key::Draft(second.id))).unwrap();
    let mut f = OpenOptions::new().write(true).open(&p).unwrap();
    f.seek(SeekFrom::Start(HEADER as u64)).unwrap();
    f.write_all(&other[HEADER..]).unwrap();
    f.set_modified(when).unwrap();
    drop(f);
    // A structurally valid replacement has its own receipt, while the
    // original receipt fails even with the same ID, size and timestamp.
    let replacement = read(&s, saved.id, false).unwrap();
    assert_eq!(replacement.snap.read(0, 5, Access::Block).unwrap(), b"other");
    assert!(s.check_backup(saved, Enc::Utf8, false).is_err());
    s.check_backup(replacement.saved, Enc::Utf8, false).unwrap();
    // A live receipt must also be checked when the timer would retire the older draft.
    let mut pending = Unverified::default();
    pending.reuse(saved, &Arc::default());
    let latest = session(saved);
    assert!(s.needs_fallback(&session(second), &latest, &latest, &pending).unwrap());
}

#[test]
fn rotating_past_a_damaged_dormant_draft_preserves_the_previous_session() {
    for named in [true, false] {
        let b = Sandbox::new();
        let mut s = b.store();
        let old = save(&s, b"recoverable", false).unwrap();
        let dormant = save(&s, b"damaged", false).unwrap();
        let mut prior = session(old);
        prior.tabs[0].path = named.then(|| r"C:\samples\Example.txt".into());
        prior.tabs[0].untitled = 12;
        prior.tabs[0].caret = 4;
        s.write_session(&prior).unwrap();
        let mut latest = session(dormant);
        latest.tabs[0].path = named.then(|| "c:/samples/example.txt".into());
        latest.tabs[0].untitled = 12;
        s.write_session(&latest).unwrap();
        let p = path(&s, Key::Draft(dormant.id));
        let mut data = fs::read(&p).unwrap();
        let last = data.len() - 5;
        data[last] ^= 1; // Outer header and trailing CRC remain untouched.
        fs::write(&p, &data).unwrap();
        let unchecked = [dormant.id].into_iter().collect();
        s.write_checked(&latest, &unchecked).unwrap();
        assert_eq!(s.generations().unwrap(), [prior.clone(), latest.clone()]);
        let other = save(&s, b"new work", false).unwrap();
        let mut next = latest;
        next.tabs.push(Entry { backup: Some(other.id), enc: Some(Enc::Utf8), untitled: 13, ..Entry::default() });
        s.write_checked(&next, &unchecked).unwrap();
        s.clean_backups().unwrap();
        drop(s);

        let mut s = b.store();
        assert_eq!(s.load().session, next);
        s.clean_backups().unwrap();
        let archived: Vec<_> = fs::read_dir(&s.folder.path)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|e| e == "bad"))
            .collect();
        assert_eq!(archived.len(), 1);
        assert_eq!(Session::decode_generation(&fs::read(&archived[0]).unwrap()).unwrap(), (1, prior));
        assert_eq!(fs::read(&p).unwrap(), data);
        s.check_backup(old, Enc::Utf8, false).unwrap();
        s.check_backup(other, Enc::Utf8, false).unwrap();
        assert!(read(&s, dormant.id, false).is_err());
    }
}

#[test]
fn a_healthy_or_unrelated_dormant_draft_does_not_stop_cleanup() {
    for same in [true, false] {
        let b = Sandbox::new();
        let mut s = b.store();
        let old = save(&s, b"first", false).unwrap();
        let current = save(&s, b"second", false).unwrap();
        let mut latest = session(current);
        latest.tabs[0].untitled = if same { 0 } else { 7 };
        s.write_session(&session(old)).unwrap();
        s.write_session(&latest).unwrap();
        // Unrelated dormant content must never be read during publication.
        let held = (!same).then(|| OpenOptions::new().read(true).share_mode(0).open(path(&s, Key::Draft(current.id))).unwrap());
        latest.tabs[0].caret = 1;
        s.write_checked(&latest, &[current.id].into_iter().collect()).unwrap();
        drop(held);
        s.clean_backups().unwrap();
        assert!(!path(&s, Key::Draft(old.id)).exists());
        s.check_backup(current, Enc::Utf8, false).unwrap();
    }
}

#[test]
fn a_draft_renamed_before_the_last_checkpoint_keeps_its_recoverable_predecessor() {
    renamed_draft(false);
}

#[test]
fn revision_changed_during_a_cross_volume_move_keeps_the_recoverable_predecessor() {
    renamed_draft(true);
}

fn renamed_draft(cross_volume: bool) {
    use fastedit_core::session::FileState;

    let b = Sandbox::new();
    let mut s = b.store();
    let named = |saved: Saved, path: &str, volume, id| Entry {
        path: Some(path.into()),
        stamp: Some(FileState { identity: Some((volume, id)), ..FileState::default() }),
        enc: Some(Enc::Utf8),
        backup: Some(saved.id),
        ..Entry::default()
    };
    let old = save(&s, b"recoverable", false).unwrap();
    let closed = save(&s, b"closed", false).unwrap();
    let mut prior = Session::default();
    prior.tabs.push(named(old, r"C:\samples\before.txt", 11, [1; 16]));
    prior.tabs.push(named(closed, r"D:\samples\closed.txt", 12, [2; 16]));
    s.write_session(&prior).unwrap();

    // A new revision was already under the new name when the editor closed.
    let damaged = save(&s, b"new revision", false).unwrap();
    let other_file = save(&s, b"same volume", false).unwrap();
    let other_volume = save(&s, b"same file ID", false).unwrap();
    let mut latest = Session::default();
    latest.tabs.push(named(other_file, r"C:\samples\other.txt", 11, [2; 16]));
    latest.tabs.push(named(other_volume, r"D:\samples\other.txt", 12, [1; 16]));
    if cross_volume {
        let mut draft = named(damaged, r"D:\samples\after.txt", 12, [3; 16]);
        draft.previous_backup = Some(old.id);
        latest.tabs.push(draft);
    } else {
        latest.tabs.push(named(damaged, r"C:\samples\after.txt", 11, [1; 16]));
    }
    s.write_session(&latest).unwrap();
    // Sharing only one half of the identity must never trigger a read.
    let held = [other_file, other_volume].map(|d| {
        OpenOptions::new().read(true).share_mode(0).open(path(&s, Key::Draft(d.id))).unwrap()
    });
    let unchecked = [other_file.id, other_volume.id, damaged.id].into_iter().collect();
    assert!(!s.needs_fallback(&prior, &latest, &latest, &unchecked).unwrap());
    drop(held);

    let p = path(&s, Key::Draft(damaged.id));
    let mut bytes = fs::read(&p).unwrap();
    let at = bytes.len() - 5;
    bytes[at] ^= 1;
    fs::write(p, bytes).unwrap();
    drop(s);

    let mut s = b.store();
    let mut next = s.load().session;
    assert_eq!(next, latest);
    next.tabs[2].mark.color = 1;
    if cross_volume {
        // The retiring draft is identified even if only the current
        // generation retained the hint. An unrelated hint is never read.
        next.tabs[2].previous_backup = Some([77; 16]);
        assert!(!s.needs_fallback(&prior, &next, &next, &unchecked).unwrap());
        assert!(s.needs_fallback(&prior, &latest, &next, &unchecked).unwrap());
    }
    s.write_checked(&next, &unchecked).unwrap();
    assert_eq!(s.load().session, next);
    s.clean_backups().unwrap();
    let archive = fs::read_dir(&s.folder.path)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|ext| ext == "bad"))
        .unwrap();
    assert_eq!(Session::decode_generation(&fs::read(archive).unwrap()).unwrap(), (1, prior));
    s.check_backup(old, Enc::Utf8, false).unwrap();
    assert!(read(&s, damaged.id, false).is_err());
}

#[test]
fn moving_a_dormant_draft_checks_the_retiring_revision_under_either_name() {
    let from = r"C:\samples\before.txt";
    let to = r"C:\samples\after.txt";
    for (retiring, damaged) in [(from, true), (to, true), (from, false)] {
        let b = Sandbox::new();
        let mut s = b.store();
        let first = save(&s, b"older revision", false).unwrap();
        let second = save(&s, b"current revision", false).unwrap();
        let mut old = session(first);
        old.tabs[0].path = Some(retiring.into());
        s.write_session(&old).unwrap();
        let mut current = session(second);
        current.tabs[0].path = Some(from.into());
        let other = save(&s, b"unrelated", false).unwrap();
        current.tabs.push(Entry { backup: Some(other.id), enc: Some(Enc::Utf8), untitled: 4, ..Entry::default() });
        s.write_session(&current).unwrap();
        if damaged {
            // Break the payload only. Checking the filename or header alone
            // would still allow cleanup to remove the recoverable revision.
            let p = path(&s, Key::Draft(second.id));
            let mut bytes = fs::read(&p).unwrap();
            let at = bytes.len() - 5;
            bytes[at] ^= 1;
            fs::write(p, bytes).unwrap();
        }
        let mut moved = current.clone();
        moved.tabs[0].path = Some(to.into());
        // A match on the old name must not extend to an unrelated ID.
        let held = OpenOptions::new().read(true).share_mode(0).open(path(&s, Key::Draft(other.id))).unwrap();
        s.write_checked(&moved, &[second.id, other.id].into_iter().collect()).unwrap();
        drop(held);
        assert_eq!(s.load().session, moved);
        if damaged {
            s.clean_backups().unwrap();
            let archive = fs::read_dir(&s.folder.path)
                .unwrap()
                .map(|e| e.unwrap().path())
                .find(|p| p.extension().is_some_and(|ext| ext == "bad"))
                .unwrap();
            assert_eq!(Session::decode_generation(&fs::read(archive).unwrap()).unwrap(), (1, old));
            s.check_backup(first, Enc::Utf8, false).unwrap();
            assert!(read(&s, second.id, false).is_err());
        } else {
            s.clean_backups().unwrap();
            assert_eq!(s.generations().unwrap(), [moved, current]);
            assert!(!path(&s, Key::Draft(first.id)).exists());
            s.check_backup(second, Enc::Utf8, false).unwrap();
        }
    }
}

fn set_aside(s: &Store, name: &str, bytes: &[u8]) {
    fs::write(s.folder.path.join(name), bytes).unwrap();
}

#[test]
fn a_readable_set_aside_record_protects_only_what_it_names() {
    let b = Sandbox::new();
    let mut s = b.store();
    let [named, orphan, current] = [b"named", b"other", b"newer"].map(|t| save(&s, t, false).unwrap());
    let mut old = session(named);
    // One it names is already gone: that must not stop the cleanup.
    old.tabs.push(Entry { backup: Some([9; 16]), enc: Some(Enc::Utf8), untitled: 2, ..Entry::default() });
    set_aside(&s, "session.0.old.bad", &old.encode_generation(7).unwrap());
    s.write_session(&session(current)).unwrap();
    s.clean_backups().unwrap();
    assert!(path(&s, Key::Draft(named.id)).exists() && path(&s, Key::Draft(current.id)).exists());
    assert!(!path(&s, Key::Draft(orphan.id)).exists());
    assert_eq!(s.left_backups().unwrap().drafts, 2);
}

#[test]
fn a_damaged_archived_draft_defers_copy_collection_but_not_other_drafts() {
    let b = Sandbox::new();
    let mut s = b.store();
    let dir = Backups::at(&s, true).unwrap();
    let src = Source::from_bytes(b"preserve".to_vec(), Enc::Utf8);
    let (base, held) = dir.save_base(&src, false, None, &mut BatchFiles::default()).unwrap();
    drop(held);
    let copy = path(&s, Key::Copy(base.id));
    let before = fs::read(&copy).unwrap();
    let damaged = save(&s, b"lost", false).unwrap();
    let other = save(&s, b"orphan", false).unwrap();
    set_aside(&s, "session.0.old.bad", &session(damaged).encode_generation(7).unwrap());
    let broken = path(&s, Key::Draft(damaged.id));
    fs::write(&broken, b"damaged").unwrap();
    s.write_session(&Session::default()).unwrap();
    s.clean_backups().unwrap();
    assert_eq!(fs::read(&copy).unwrap(), before);
    assert_eq!(fs::read(&broken).unwrap(), b"damaged");
    assert!(!path(&s, Key::Draft(other.id)).try_exists().unwrap());
    assert!(!s.since.borrow().fresh.contains(&Key::Draft(other.id)));
    assert!(s.since.borrow().fresh.contains(&Key::Draft(damaged.id)));
}

#[test]
fn losing_both_session_records_keeps_their_drafts_through_cleanup_and_restart() {
    let b = Sandbox::new();
    let mut s = b.store();
    let old = [save(&s, b"first", false).unwrap(), save(&s, b"second", false).unwrap()];
    for item in old {
        s.write_session(&session(item)).unwrap();
    }
    let drafts = old.map(|item| path(&s, Key::Draft(item.id)));
    let snapshot = || drafts.each_ref().map(|p| fs::read(p).unwrap());
    let before = snapshot();
    for name in SLOTS {
        fs::write(s.folder.path.join(name), b"damaged").unwrap();
    }
    drop(s);
    let mut s = b.store();
    let loaded = s.load();
    assert!(SLOTS.iter().all(|name| loaded.warning.contains(name)));
    for content in [&b"third"[..], b"fourth"] {
        let saved = save(&s, content, false).unwrap();
        s.write_session(&session(saved)).unwrap();
    }
    s.clean_backups().unwrap();
    assert_eq!(snapshot(), before);
    drop(s);
    let mut s = b.store();
    assert!(!s.load().notice.is_empty());
    assert_eq!(s.set_aside().unwrap().len(), 2);
    s.clean_backups().unwrap();
    assert_eq!(snapshot(), before);
}

#[test]
fn an_unreadable_set_aside_record_leaves_only_later_files_of_this_run_collectable() {
    let b = Sandbox::new();
    let mut s = b.store();
    let before = save(&s, b"before", false).unwrap();
    set_aside(&s, "session.0.first.bad", b"broken");
    s.load();
    let later = save(&s, b"later", false).unwrap();
    let current = save(&s, b"current", false).unwrap();
    s.write_session(&session(current)).unwrap();
    s.clean_backups().unwrap();
    let exists = |s: &Store, saved: Saved| path(s, Key::Draft(saved.id)).exists();
    assert!(exists(&s, before) && exists(&s, current) && !exists(&s, later));
    assert!(s.since.borrow().fresh == HashSet::from([Key::Draft(current.id)]));
    // Another one appears: what came before it is unknown again.
    let between = save(&s, b"between", false).unwrap();
    set_aside(&s, "session.1.second.bad", b"broken");
    s.clean_backups().unwrap();
    let after = save(&s, b"after", false).unwrap();
    s.clean_backups().unwrap();
    assert!(exists(&s, between) && !exists(&s, after));
    assert!(s.since.borrow().fresh.is_empty());
    // A later run has created none of what it finds.
    drop(s);
    let mut s = b.store();
    s.load();
    s.clean_backups().unwrap();
    assert!(exists(&s, before) && exists(&s, between));
}

#[test]
fn discard_removes_only_what_the_checkpoint_created() {
    let b = Sandbox::new();
    let mut s = b.store();
    let old = save(&s, b"published", false).unwrap();
    s.write_session(&session(old)).unwrap();
    let mut batch = BatchFiles::default();
    let src = Source::from_bytes(b"unpublished".to_vec(), Enc::Utf8);
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    let new = s.stage_backup(&snap, &src, false, None, &mut batch).unwrap();
    s.discard(batch);
    assert!(!path(&s, Key::Draft(new.id)).exists());
    assert!(path(&s, Key::Draft(old.id)).exists());
}

#[test]
fn only_a_machine_or_disk_without_efs_counts_as_unable_to_encrypt() {
    let b = Sandbox::new();
    let s = b.store();
    for code in [6004, 6014, 6015] {
        assert!(s.cannot_encrypt(&io::Error::from_raw_os_error(code)));
    }
    // CI and explicit local EFS runs require a supporting test volume.
    if cfg!(feature = "efs-ci") || std::env::var_os("GITHUB_ACTIONS").is_some() {
        for code in [5, 32, 112, 6000, 6006] {
            assert!(!s.cannot_encrypt(&io::Error::from_raw_os_error(code)));
        }
    }
}

#[test]
fn clearing_recent_preserves_the_recoverable_archive_and_its_draft_after_a_failed_rotation() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut store = b.store();
    let earlier = save(&store, b"recoverable", false).unwrap();
    let later = save(&store, b"latest", false).unwrap();
    let mut prior = session(earlier);
    prior.recent.push(r"C:\samples\earlier.txt".into());
    let mut current = session(later);
    current.recent.push(r"C:\samples\current.txt".into());
    store.write_session(&prior).unwrap();
    store.write_session(&current).unwrap();
    let path = path(&store, Key::Draft(later.id));
    let mut damaged = fs::read(&path).unwrap();
    let at = damaged.len() - 5;
    damaged[at] ^= 1;
    fs::write(&path, &damaged).unwrap();
    let next = session(later);
    let unchecked = [later.id].into_iter().collect();
    let failed = fail_at(Point::BeforeRename, 112, || store.write_checked(&next, &unchecked));
    assert!(failed.is_err() && !store.unsure());
    assert!(store.clean_backups().is_err());
    let archived = store.set_aside().unwrap();
    assert_eq!(archived.len(), 1);
    let archive = store.folder.path.join(&archived[0]);
    assert_eq!(fs::read(&archive).unwrap(), prior.encode_generation(1).unwrap());
    drop(store);

    let mut store = b.store();
    assert_eq!(store.load().session, current);
    assert!(store.clean_backups().is_err());
    store.check_backup(earlier, Enc::Utf8, false).unwrap();
    store.write_checked(&next, &unchecked).unwrap();
    assert!(store.forget_old_recent().unwrap().is_none());
    prior.recent.clear();
    assert_eq!(fs::read(&archive).unwrap(), prior.encode_generation(1).unwrap());
    assert_eq!(store.generations().unwrap(), [next.clone(), next]);
    store.clean_backups().unwrap();
    store.check_backup(earlier, Enc::Utf8, false).unwrap();
    assert_eq!(fs::read(path).unwrap(), damaged);
}

#[test]
fn unreadable_archives_explain_why_older_backups_can_accumulate_across_restarts() {
    let b = Sandbox::new();
    let mut store = b.store();
    set_aside(&store, "session.0.bad.bad", b"unreadable");
    let notice = store.load().notice;
    assert!(notice.contains("清理") && notice.contains("備份"), "{notice}");
    let folder = store.folder.path.join(FOLDER);
    assert!(!folder.exists());
    fs::write(&folder, b"unrelated").unwrap();
    assert!(store.load().notice.contains("無法統計"));
    assert_eq!(fs::read(&folder).unwrap(), b"unrelated");
    fs::remove_file(&folder).unwrap();
    let mut kept = Vec::new();
    for _ in 0..3 {
        let saved = save(&store, b"keep across restart", false).unwrap();
        kept.push(path(&store, Key::Draft(saved.id)));
        store.write_session(&session(saved)).unwrap();
        store.clean_backups().unwrap();
        drop(store);
        store = b.store();
        let notice = store.load().notice;
        let total: u64 = kept.iter().map(|p| fs::metadata(p).unwrap().len()).sum();
        assert!(notice.contains(&format!("{total} 位元組")), "{notice}");
        assert!(kept.iter().all(|p| p.exists()));
    }
}

thread_local! {
    pub(super) static NAME_UNAVAILABLE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static CANCEL_SCAN: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    pub(super) static STOP_CHECK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[test]
fn exiting_while_verifying_a_dormant_draft_leaves_no_session_temporary() {
    const ARGS: [&str; 3] = [
        "--exact",
        "files::store::backup::tests::exiting_while_verifying_a_dormant_draft_leaves_no_session_temporary",
        "--test-threads=1",
    ];
    const CHILD: &str = "FASTEDIT_TEST_DRAFT_CHECK";
    if let Some(name) = std::env::var_os(CHILD).filter(|_| std::env::args_os().skip(1).eq(ARGS)) {
        let nonce = name.to_str().unwrap().strip_prefix("backup-").unwrap();
        assert!(crate::files::is_copy_name(&format!("{nonce}.tmp")));
        let root = crate::session::tests::test_root().join(name);
        let held = options()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .open(&root).unwrap();
        let meta = held.metadata().unwrap();
        assert!(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
        let base = root.join("writer");
        fs::create_dir(&base).unwrap();
        let mut store = Store::at(base).unwrap();
        for n in [1, 2] {
            let saved = save(&store, &[n], false).unwrap();
            let mut record = session(saved);
            record.recent.push(format!(r"C:\sample\{n}.txt"));
            store.write_session(&record).unwrap();
        }
        let mut next = store.load().session;
        next.recent = vec![r"C:\sample\new.txt".into()];
        let unchecked = [next.tabs[0].backup.unwrap()].into_iter().collect();
        STOP_CHECK.set(true);
        store.write_checked(&next, &unchecked).unwrap();
        panic!("the retiring draft was not checked");
    }
    let b = Sandbox::new();
    // Keep the child harness output out of the parent suite's test list.
    let status = crate::diagnostics::test_output(
        std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS).env(CHILD, b.0.file_name().unwrap()),
        30_000,
    ).unwrap().status;
    assert_eq!(status.code(), Some(77));
    let mut store = Store::at(b.0.join("writer")).unwrap();
    assert!(store.load().warning.is_empty());
    let records = store.generations().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.tabs[0].backup.is_some() && !r.recent.is_empty()));
    assert!(fs::read_dir(&store.folder.path).unwrap().all(|p| p.unwrap().path().extension().is_none_or(|x| x != "tmp")));
}
