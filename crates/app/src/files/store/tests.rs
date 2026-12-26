use super::*;
use crate::files::tests::junction;
use fastedit_core::session::Entry;

// No access to a real profile, and no common directory between test cases.
struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
        let target = project.join("target");
        fs::create_dir_all(&target).unwrap();
        let root = target.join(format!("store-{}", unique()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }
    fn store(&self) -> Store {
        Store::at(self.0.clone()).unwrap()
    }
    fn dir(&self) -> PathBuf {
        self.0.join("FastEdit").join(FOLDER)
    }
    fn archived(&self) -> Vec<PathBuf> {
        fs::read_dir(self.dir())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| p.extension().is_some_and(|ext| ext == "bad"))
            .collect()
    }
}
impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn session(n: u32) -> Session {
    let path = format!(r"C:\tests\file-{n}.txt");
    let entry = Entry { path: Some(path.clone()), ..Default::default() };
    Session { tabs: vec![entry], recent: vec![path], active: 0 }
}

#[test]
fn crash_report_never_replaces_an_existing_file_or_follows_links() {
    let b = Sandbox::new();
    let root = b.0.join("FastEdit");
    let note = root.join("crash.txt");
    let _store = b.store();
    crash_at(&b.0, "sample.rs:7").unwrap();
    assert!(crash_at(&b.0, "later.rs:8").is_err());
    assert_eq!(fs::read_to_string(&note).unwrap(), format!("FastEdit {}\nsample.rs:7\n", env!("CARGO_PKG_VERSION")));
    fs::remove_file(&note).unwrap();
    let original = b.0.join("document.txt");
    fs::write(&original, b"unchanged").unwrap();
    fs::hard_link(&original, &note).unwrap();
    assert!(crash_at(&b.0, "later.rs:9").is_err());
    assert_eq!(fs::read(&original).unwrap(), b"unchanged");
    assert_eq!(fs::read(&note).unwrap(), b"unchanged");
}

#[test]
fn crash_report_stays_out_of_redirected_application_folders() {
    let b = Sandbox::new();
    let outside = b.0.join("outside");
    fs::create_dir(&outside).unwrap();
    junction(&b.0.join("FastEdit"), &outside);
    assert!(crash_at(&b.0, "sample.rs:10").is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}

#[test]
fn an_absent_session_is_not_created_by_a_move_notification() {
    let b = Sandbox::new();
    assert!(matches!(Store::lease(b.0.clone(), false), Err(e) if e.kind() == io::ErrorKind::NotFound));
    assert!(fs::read_dir(&b.0).unwrap().next().is_none());
    let mut writer = b.store();
    writer.write_session(&session(1)).unwrap();
    assert!(matches!(Store::lease(b.0.clone(), false), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
    drop(writer);
    assert_eq!(Store::lease(b.0.clone(), false).unwrap().load().session, session(1));
}

#[test]
fn one_writer_and_a_stale_lock_is_never_truncated() {
    fn require_send<T: Send>() {}
    require_send::<Store>();
    let b = Sandbox::new();
    fs::create_dir_all(b.dir()).unwrap();
    let lock = b.dir().join(LOCK);
    fs::write(&lock, b"stale").unwrap();
    let mut owner = b.store();
    assert!(owner.load().warning.is_empty());
    assert!(owner.generations().is_err());
    let other = b.0.clone();
    std::thread::spawn(move || {
        assert!(Store::at(other).is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock));
    })
    .join()
    .unwrap();
    assert_eq!(fs::read_dir(b.dir()).unwrap().count(), 1);
    drop(owner);
    assert_eq!(fs::read(lock).unwrap(), b"stale");
    assert!(b.store().load().warning.is_empty());
}

#[test]
fn clearing_recent_also_reaches_the_fallback_without_removing_its_tabs() {
    let b = Sandbox::new();
    let mut s = b.store();
    let old = session(1);
    s.write_session(&old).unwrap();
    let new = session(2);
    s.write_session(&new).unwrap();
    s.forget_old_recent().unwrap();
    assert_eq!(s.load().session, new);
    fs::write(b.dir().join(SLOTS[1]), b"broken").unwrap();
    let fallback = s.load();
    assert_eq!(fallback.session.tabs, old.tabs);
    assert!(fallback.session.recent.is_empty());
    assert!(!fallback.warning.is_empty());
}

#[test]
fn switching_off_backup_retires_old_drafts_without_losing_file_tabs() {
    let b = Sandbox::new();
    let mut s = b.store();
    let mut old = session(17);
    old.tabs[0].backup = Some([7; 16]);
    old.tabs[0].previous_backup = Some([6; 16]);
    old.tabs[0].caret = 23;
    old.tabs.insert(0, Entry { backup: Some([9; 16]), ..Default::default() });
    old.active = 1;
    s.write_session(&old).unwrap();
    let latest = session(21);
    s.write_session(&latest).unwrap();
    s.forget_old_drafts().unwrap();
    assert_eq!(s.generations().unwrap(), [session(17), latest]);
}

#[test]
fn disabling_backup_never_restores_the_disk_file_as_its_unsaved_conversion() {
    use crate::app::App;
    use crate::conversion::Action;
    use crate::window::{posted_alone, run_posted};
    use fastedit_core::{convert::Target, Access, Enc};
    use windows::Win32::Foundation::HWND;

    let _one = posted_alone();
    let b = Sandbox::new();
    let path = b.0.join("original.txt");
    let bytes = "\u{feff}原始文字\r\nabc".as_bytes();
    fs::write(&path, bytes).unwrap();
    let start = || {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.begin_session(Some(b.0.clone()));
        run_posted(&mut a, |a| a.can_change_backup() && a.tab().buf.wanted.is_none());
        a
    };
    let mut a = start();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted.is_none() && a.can_change_format());
    a.change_format(Action::Rewrite(Target::Encoding { enc: Enc::Utf16Le, bom: true }));
    run_posted(&mut a, |a| a.tab().buf.changing.is_none());
    assert_eq!(a.tab().buf.doc.snapshot().enc, Enc::Utf16Le);
    a.checkpoint(true);
    run_posted(&mut a, |a| a.can_change_backup());
    assert!(a.tab().buf.protected());
    a.set_backup(false);
    run_posted(&mut a, |a| a.can_change_backup());
    assert!(a.tab().buf.doc.dirty() && !a.tab().buf.protected());
    crate::watch::unwatch(a.id());
    drop(a);

    let mut store = b.store();
    assert!(!store.load().settings.backup);
    let generations = store.generations().unwrap();
    assert_eq!(generations.len(), 2);
    for record in generations {
        assert_eq!(record.tabs.len(), 1);
        assert_eq!(record.tabs[0].backup, None);
        assert_eq!(record.tabs[0].enc, Some(Enc::Utf8));
    }
    drop(store);
    fs::write(b.dir().join(SLOTS[1]), b"damaged").unwrap();
    let a = start();
    let snap = a.tab().buf.doc.snapshot();
    assert_eq!(a.tab().buf.path.as_ref(), Some(&path));
    assert_eq!((snap.enc, a.tab().buf.start), (Enc::Utf8, 3));
    assert_eq!(snap.read(0, snap.len(), Access::Cached).unwrap(), bytes);
    assert_eq!(fs::read(path).unwrap(), bytes);
    crate::watch::unwatch(a.id());
}

#[test]
fn an_unmatched_draft_cannot_supply_the_encoding_for_the_file_on_disk() {
    use fastedit_core::{session::FileState, Enc};

    let b = Sandbox::new();
    let mut store = b.store();
    let mut old = session(1);
    old.tabs[0].enc = Some(Enc::Utf16Be);
    old.tabs[0].backup = Some([1; 16]);
    old.tabs[0].stamp = Some(FileState { modified: 1, ..Default::default() });
    old.tabs[0].digest = Some([6; 32]);
    old.tabs.push(Entry { enc: Some(Enc::Big5), ..session(2).tabs.remove(0) });
    old.tabs.push(Entry {
        enc: Some(Enc::Utf16Le),
        stamp: Some(FileState { len: 2, ..Default::default() }),
        backup: Some([2; 16]),
        ..session(3).tabs.remove(0)
    });
    store.write_session(&old).unwrap();
    let mut current = session(1);
    current.tabs[0].stamp = Some(FileState { modified: 2, ..Default::default() });
    current.tabs[0].enc = Some(Enc::Windows1252);
    current.tabs[0].digest = old.tabs[0].digest;
    current.tabs.push(Entry { enc: Some(Enc::Windows1252), backup: None, ..old.tabs[2].clone() });
    store.write_session(&current).unwrap();
    store.forget_old_drafts().unwrap();
    old.tabs[0].backup = None;
    old.tabs[0].enc = None;
    old.tabs[2].backup = None;
    old.tabs[2].enc = None;
    assert_eq!(store.generations().unwrap(), [old, current]);
}

#[test]
fn an_unreadable_current_generation_leaves_the_older_draft_intact() {
    let b = Sandbox::new();
    let mut store = b.store();
    let mut old = session(1);
    old.tabs[0].backup = Some([3; 16]);
    old.tabs[0].enc = Some(fastedit_core::Enc::Utf16Le);
    store.write_session(&old).unwrap();
    let current = session(1);
    store.write_session(&current).unwrap();
    let busy = OpenOptions::new().read(true).share_mode(0).open(b.dir().join(SLOTS[1])).unwrap();
    assert!(store.forget_old_drafts().is_err());
    drop(busy);
    assert_eq!(store.generations().unwrap(), [old, current]);
}

#[test]
fn rotation_rechecks_both_versions_and_falls_back_by_generation() {
    let b = Sandbox::new();
    let mut store = b.store();
    let [a, z] = SLOTS.map(|name| b.dir().join(name));
    store.write_session(&session(1)).unwrap();
    let first = fs::read(&a).unwrap();
    store.write_session(&session(2)).unwrap();
    assert_eq!(fs::read(&a).unwrap(), first);
    let second = fs::read(&z).unwrap();
    store.write_session(&session(3)).unwrap();
    store.write_session(&session(3)).unwrap();
    assert_eq!(fs::read(&z).unwrap(), second);
    assert_eq!(store.generations().unwrap(), [session(3), session(2)]);
    drop(store);
    // Rewriting the older file changes its timestamp, not its generation.
    fs::write(&z, &second).unwrap();
    let mut store = b.store();
    assert_eq!(store.load().session, session(3));
    let mut corrupt = fs::read(&a).unwrap();
    corrupt[20] ^= 1;
    fs::write(&a, &corrupt).unwrap();
    let restored = store.load();
    assert_eq!(restored.session, session(2));
    assert!(restored.warning.contains(SLOTS[0]));
    assert!(store.generations().is_err());
    store.write_session(&session(4)).unwrap();
    assert_eq!(fs::read(&z).unwrap(), second);
    assert_eq!(store.load().session, session(4));
    let bad = b.archived();
    assert_eq!(bad.len(), 1);
    assert_eq!(fs::read(&bad[0]).unwrap(), corrupt);
    assert!(store.generations().is_err());
}

#[test]
fn two_bad_records_are_kept_even_after_resuming_writes() {
    let b = Sandbox::new();
    let mut store = b.store();
    let [a, z] = SLOTS.map(|name| b.dir().join(name));
    fs::write(&a, b"broken").unwrap();
    let huge = session::MAX_BYTES as u64 + 65_536;
    File::create_new(&z).unwrap().set_len(huge).unwrap();
    let restored = store.load();
    assert_eq!(restored.session, Session::default());
    assert!(SLOTS.iter().all(|name| restored.warning.contains(name)));
    assert_eq!(fs::read(&a).unwrap(), b"broken");
    assert_eq!(fs::metadata(&z).unwrap().len(), huge);
    store.write_session(&session(1)).unwrap();
    store.write_session(&session(2)).unwrap();
    assert_eq!(store.load().session, session(2));
    let bad = b.archived();
    assert_eq!(bad.len(), 2);
    assert!(bad.iter().any(|p| fs::metadata(p).unwrap().len() == huge));
    assert!(bad.iter().any(|p| fs::metadata(p).unwrap().len() == 6 && fs::read(p).unwrap() == b"broken"));
    drop(store);
    let mut reopened = b.store();
    assert_eq!(reopened.load().session, session(2));
    assert!(reopened.generations().is_err());
}

#[test]
fn an_unusable_path_or_exhausted_counter_cannot_replace_a_valid_session() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&session(1)).unwrap();
    let [a, z] = SLOTS.map(|name| b.dir().join(name));
    let first = fs::read(&a).unwrap();
    for path in [r"C:\tests\file:extra", r"\\.\pipe\example"] {
        let mut invalid = session(2);
        invalid.recent = vec![path.into()];
        assert!(check_paths(&invalid).is_err());
        assert!(store.write_session(&invalid).is_err());
        invalid.recent.clear();
        invalid.tabs[0].path = Some(path.into());
        assert!(check_paths(&invalid).is_err());
        assert!(store.write_session(&invalid).is_err());
    }
    assert!(!z.exists());
    let last = session(2).encode_generation(u64::MAX).unwrap();
    fs::write(&z, &last).unwrap();
    assert!(store.generations().is_err());
    assert_eq!(store.load().session, session(2));
    assert!(store.write_session(&session(3)).is_err());
    assert_eq!(fs::read(&a).unwrap(), first);
    assert_eq!(fs::read(&z).unwrap(), last);
}

#[test]
fn settings_report_the_bad_line_and_keep_external_edits() {
    let b = Sandbox::new();
    let mut store = b.store();
    let path = b.dir().join(SETTINGS);
    let prefs = Settings { recent: false, font_size: 22, ..Default::default() };
    assert!(!store.needs_settings());
    assert_eq!(store.load().settings, Settings::default());
    assert!(store.needs_settings() && !path.exists());
    store.write_settings(&Settings::default()).unwrap();
    assert!(!store.needs_settings());
    store.write_settings(&prefs).unwrap();
    assert_eq!(store.load().settings, prefs);
    for bytes in [b"version=1\nrecent=oops".to_vec(), vec![b'a'; settings::MAX_BYTES + 1]] {
        fs::write(&path, &bytes).unwrap();
        let loaded = store.load();
        assert_eq!(loaded.settings, Settings::default());
        assert!(loaded.warning.contains(if bytes.len() > settings::MAX_BYTES { "第 1 行" } else { "第 2 行" }));
        assert!(!store.needs_settings());
        assert!(store.write_settings(&prefs).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
    }
    fs::write(&path, prefs.encode()).unwrap();
    assert_eq!(store.load().settings, prefs);
    let external = b"version=1\n# changed outside\n";
    fs::write(&path, external).unwrap();
    assert!(store.write_settings(&prefs).is_err());
    assert_eq!(fs::read(&path).unwrap(), external);
}

#[test]
fn errors_before_the_rename_leave_both_generations_untouched() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&session(1)).unwrap();
    store.write_session(&session(2)).unwrap();
    let snapshot = || SLOTS.map(|name| fs::read(b.dir().join(name)).unwrap());
    let before = snapshot();
    let replacement = session(3).encode_generation(3).unwrap();
    let result = store.publish(
        SLOTS[0],
        |partial| {
            partial.write_all(&replacement[..8])?;
            Err(io::ErrorKind::StorageFull.into())
        },
        || panic!("cannot publish a partial file"),
    );
    assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::StorageFull));
    assert_eq!(snapshot(), before);
    // If the destination unexpectedly exists the no-replace rename fails.
    assert!(store.publish(SLOTS[0], |f| f.write_all(&replacement), || Ok(false)).is_err());
    assert_eq!(snapshot(), before);
    assert_eq!(fs::read_dir(b.dir()).unwrap().count(), 3);
    let busy = OpenOptions::new().read(true).share_mode(0).open(b.dir().join(SLOTS[1])).unwrap();
    assert_eq!(store.load().session, session(1));
    assert!(store.generations().is_err());
    assert!(store.write_session(&session(3)).is_err());
    drop(busy);
    // The previously unseen newer generation cannot be overwritten blindly.
    assert!(store.write_session(&session(3)).is_err());
    assert_eq!(snapshot(), before);
    assert_eq!(store.load().session, session(2));
    store.write_session(&session(3)).unwrap();
    assert_eq!(store.load().session, session(3));
    assert!(b.archived().is_empty());
}

#[test]
fn a_hard_link_cannot_be_used_as_a_lease_session_or_preference() {
    for name in [LOCK, SLOTS[0], SLOTS[1], SETTINGS] {
        let b = Sandbox::new();
        fs::create_dir_all(b.dir()).unwrap();
        let outside = b.0.join("outside");
        let bytes =
            if name == SETTINGS { Settings { font_size: 30, ..Default::default() }.encode() } else { session(1).encode().unwrap() };
        fs::write(&outside, &bytes).unwrap();
        let link = b.dir().join(name);
        fs::hard_link(&outside, &link).unwrap();
        if name == LOCK {
            assert!(Store::at(b.0.clone()).is_err());
        } else {
            let mut store = b.store();
            let loaded = store.load();
            assert!(!loaded.warning.is_empty());
            assert_eq!(loaded.session, Session::default());
            assert_eq!(loaded.settings, Settings::default());
            if name == SETTINGS {
                assert!(!store.needs_settings());
                assert!(store.write_settings(&Settings::default()).is_err());
            } else {
                assert!(store.write_session(&session(2)).is_err());
                assert!(store.generations().is_err());
            }
        }
        assert_eq!(fs::read(&outside).unwrap(), bytes);
        assert_eq!(fs::read(&link).unwrap(), bytes);
    }
}

#[test]
fn private_folders_cannot_redirect_access_or_be_swapped_under_a_writer() {
    for depth in 0..2 {
        let b = Sandbox::new();
        let target = b.0.join("outside");
        fs::create_dir(&target).unwrap();
        let link = if depth == 0 { b.0.join("FastEdit") } else { b.dir() };
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        junction(&link, &target);
        assert!(Store::at(b.0.clone()).is_err());
        assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    }
    let b = Sandbox::new();
    let mut store = b.store();
    assert!(fs::rename(b.dir(), b.0.join("moved")).is_err());
    let outside = b.0.join("outside");
    fs::create_dir(&outside).unwrap();
    junction(&b.dir().join(SLOTS[0]), &outside);
    assert!(!store.load().warning.is_empty());
    assert!(store.write_session(&session(1)).is_err());
    assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
}
