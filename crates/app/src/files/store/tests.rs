use super::*;
use crate::files::tests::junction;
use fastedit_core::session::Entry;

// No access to a real profile, and no common directory between test cases.
struct Sandbox(PathBuf);
impl Sandbox {
    fn new() -> Self {
        let target = crate::session::tests::test_root();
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
fn native_fault_is_logged_by_a_worker_then_chains_to_the_prior_filter() {
    use windows::Win32::System::{
        Diagnostics::Debug::{RaiseException, SetErrorMode, SetUnhandledExceptionFilter, EXCEPTION_CONTINUE_EXECUTION, EXCEPTION_POINTERS, SEM_NOGPFAULTERRORBOX},
        Threading::ExitProcess,
    };
    const ARGS: [&str; 3] = [
        "--exact", "files::store::tests::native_fault_is_logged_by_a_worker_then_chains_to_the_prior_filter", "--test-threads=1",
    ];
    const CHILD: &str = "FASTEDIT_TEST_EXCEPTION";
    const EXIT: u32 = 71;
    // SAFETY: only installed in the test child, which has no user data or
    // editor window. Resume after our first continuable exception only.
    // Terminate on the second one without invoking a crash dialog.
    unsafe extern "system" fn previous(info: *const EXCEPTION_POINTERS) -> i32 {
        // SAFETY: the exception record is live for the duration of the callback.
        let code = unsafe { (*(*info).ExceptionRecord).ExceptionCode.0 as u32 };
        if code == 0xE0424A51 { return EXCEPTION_CONTINUE_EXECUTION }
        unsafe { ExitProcess(if code == 0xE0424A52 { EXIT } else { 72 }) }
    }

    if let Some(name) = std::env::var_os(CHILD).filter(|_| std::env::args_os().skip(1).eq(ARGS)) {
        let name = name.to_str().unwrap();
        assert!(name.strip_prefix("store-").is_some_and(|s| !s.is_empty() && s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-')));
        TEST_LOG_BASE.set(crate::session::tests::test_root().join(name)).unwrap();
        // SAFETY: throw two application-defined exceptions in the isolated
        // test process. No invalid memory access or document is involved.
        unsafe {
            SetErrorMode(SEM_NOGPFAULTERRORBOX);
            SetUnhandledExceptionFilter(Some(previous));
        }
        crate::diagnostics::install_native();
        assert!(!crate::diagnostics::missed());
        unsafe {
            RaiseException(0xE0424A51, 0, Some(&[0x23456789]));
            assert!(!crate::diagnostics::missed());
            RaiseException(0xE0424A52, 1, Some(&[0x23456789]));
        }
        panic!("exception unexpectedly returned");
    }

    let b = Sandbox::new();
    let status = crate::diagnostics::test_output(
        std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS).env(CHILD, b.0.file_name().unwrap()),
        30_000,
    ).unwrap().status;
    assert_eq!(status.code(), Some(EXIT as i32));
    let logs = b.0.join("FastEdit").join("Logs");
    let mut text = String::new();
    for item in fs::read_dir(&logs).unwrap() {
        let file = item.unwrap();
        assert!(file.file_name().to_string_lossy().starts_with("crash-"));
        text.push_str(&fs::read_to_string(file.path()).unwrap());
    }
    assert_eq!(text.matches("event=E091 stage=Exception").count(), 2);
    assert_eq!(text.matches("code=0xE0424A51").count(), 1);
    assert_eq!(text.matches("code=0xE0424A52").count(), 1);
    assert!(!text.contains("23456789") && !text.contains("591751049"));
    assert!(!text.contains('/') && !text.contains('\\'));
}

#[test]
fn errors_and_panics_leave_separate_private_traces() {
    // The hook is process-wide. Only change it in an isolated test process
    // with an explicitly chosen synthetic local folder.
    use crate::diagnostics::{self, Stage};
    const ARGS: [&str; 4] = [
        "--exact", "files::store::tests::errors_and_panics_leave_separate_private_traces", "--test-threads=1", "--nocapture",
    ];
    const PASSED: &str = "isolated diagnostics verified";
    if !std::env::args_os().skip(1).eq(ARGS) {
        let output = crate::diagnostics::test_output(
            std::process::Command::new(std::env::current_exe().unwrap()).args(ARGS), 30_000,
        ).unwrap();
        assert!(output.status.success() && String::from_utf8_lossy(&output.stdout).contains(PASSED));
        return;
    }
    let b = Sandbox::new();
    TEST_LOG_BASE.set(b.0.clone()).unwrap();
    crate::background::FAIL.set(true);
    diagnostics::failure(Stage::Read, None);
    crate::background::FAIL.set(false);
    assert!(diagnostics::missed());
    let err = File::open(b.0.join("synthetic-path.txt")).unwrap_err();
    let _ = crate::app::Ask::error(Stage::Open, err.raw_os_error(), "synthetic-path.txt synthetic-text".into());
    let mut app = crate::app::App::new(windows::Win32::Foundation::HWND::default(), 96.0).unwrap();
    let buf = &mut app.tabs[0].buf;
    buf.doc.edit(0, 0, b"synthetic-content", 0, fastedit_core::EditKind::Single);
    let (id, token) = (buf.doc.revision(), buf.token);
    for code in [5, 32, 112] {
        let error = io::Error::from_raw_os_error(code);
        app.save_ended(0, Err(error.into()), "synthetic-path.txt".into(), false, id, token);
        assert!(app.tabs[0].buf.doc.dirty());
        assert!(matches!(app.modals.pop_front().unwrap().ask, crate::app::Ask::Error(text) if text.contains("synthetic-path.txt")));
    }
    diagnostics::failure(Stage::Backup, None);
    // Exercise an error shown only in the search bar. The running logger
    // must still accept events when new worker threads cannot be created.
    crate::background::FAIL.set(true);
    app.find("synthetic-content".into(), false);
    crate::background::FAIL.set(false);
    assert_eq!(app.tabs[0].view.find_note, "系統資源不足，無法開始搜尋");
    diagnostics::finish();
    let original = std::panic::take_hook();
    std::panic::set_hook(Box::new(|info| {
        let _ = diagnostics::panic_report(info.location());
    }));
    for _ in 0..2 {
        assert!(std::panic::catch_unwind(|| panic!("synthetic-payload")).is_err());
    }
    std::panic::set_hook(original);
    let root = b.0.join("FastEdit");
    let legacy = fs::read_to_string(root.join("crash.txt")).unwrap();
    let mut records = String::new();
    for file in fs::read_dir(root.join("Logs")).unwrap() {
        let path = file.unwrap().path();
        let content = fs::read_to_string(&path).unwrap();
        for line in content.lines().skip(1) {
            assert!(line.contains("Z FastEdit ") && line.contains(" exe+rva="));
            assert_eq!(line.contains("stage=Panic"), path.file_name().unwrap().to_string_lossy().trim_start_matches("more-").starts_with("crash-"));
        }
        records.push_str(&content);
    }
    for text in [&legacy, &records] {
        assert!(!text.contains("synthetic") && !text.contains(&b.0.to_string_lossy()[..]));
        assert!(!text.contains('/') && !text.contains('\\'));
    }
    assert_eq!(records.matches("stage=Panic").count(), 2);
    assert_eq!(records.matches("stage=Open").count(), 1);
    assert_eq!(records.matches("stage=Backup").count(), 1);
    assert_eq!(records.matches("event=E013 stage=Search at=find.rs:").count(), 1);
    assert!(records.contains("code=0x00000002"));
    assert_eq!(records.matches("stage=Save").count(), 3);
    for code in ["code=0x00000005", "code=0x00000020", "code=0x00000070"] {
        assert_eq!(records.lines().filter(|l| l.contains("stage=Save") && l.contains(code)).count(), 1);
    }
    println!("{PASSED}");
}

#[test]
fn diagnostics_append_by_day_without_replacing_collisions_links_or_partial_records() {
    let b = Sandbox::new();
    let log = b.0.join("FastEdit").join("Logs");
    let crash = crate::diagnostics::example(true);
    let error = crate::diagnostics::example(false);
    diagnostic_at(&b.0, &crash).unwrap();
    diagnostic_at(&b.0, &crash).unwrap();
    let note = log.join(crash.name());
    let lines = fs::read_to_string(&note).unwrap();
    assert_eq!(lines.lines().count(), 3);
    assert!(lines.ends_with(&crash.line().repeat(2)));
    let original = b.0.join("untouched.txt");
    fs::write(&original, "untouched").unwrap();
    fs::hard_link(&original, log.join(error.name())).unwrap();
    diagnostic_at(&b.0, &error).unwrap();
    let more = log.join(format!("more-{}", error.name()));
    assert!(fs::read_to_string(&more).unwrap().ends_with(&error.line()));
    fs::write(&more, "other data").unwrap();
    assert!(diagnostic_at(&b.0, &error).is_err());
    assert_eq!(fs::read(&more).unwrap(), b"other data");
    assert_eq!(fs::read(&original).unwrap(), b"untouched");
    OpenOptions::new().append(true).open(&note).unwrap().write_all(b"unfinished").unwrap();
    diagnostic_at(&b.0, &crash).unwrap();
    assert_eq!(fs::read_to_string(&note).unwrap(), lines + "unfinished");
    let overflow = log.join(format!("more-{}", crash.name()));
    let mut full = OpenOptions::new().write(true).open(&overflow).unwrap();
    full.set_len(LOG_LIMIT - 1).unwrap();
    std::io::Seek::seek(&mut full, std::io::SeekFrom::End(0)).unwrap();
    full.write_all(b"\n").unwrap();
    drop(full);
    assert!(diagnostic_at(&b.0, &crash).is_err());
    assert_eq!(fs::metadata(overflow).unwrap().len(), LOG_LIMIT);
}

#[test]
fn a_rejected_new_log_segment_leaves_the_name_available() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let logs = PrivateFolder::open(&local_base(&b.0).unwrap(), "Logs", true).unwrap();
    let record = crate::diagnostics::example(false);
    let name = record.name();
    for segment in [&name, &format!("more-{name}")] {
        let result = log_segment(&logs, segment, LOG_LIMIT);
        assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::FileTooLarge));
        assert!(!logs.path.join(segment).try_exists().unwrap());
        let header = fail_at(Point::LogHeader, 112, || log_segment(&logs, segment, 1));
        assert!(header.is_err_and(|e| e.raw_os_error() == Some(112)));
        assert!(!logs.path.join(segment).try_exists().unwrap());
    }
    diagnostic_at(&b.0, &record).unwrap();
    assert!(fs::read_to_string(logs.path.join(&name)).unwrap().ends_with(&record.line()));
    assert!(!logs.path.join(format!("more-{name}")).try_exists().unwrap());
}

#[test]
fn diagnostics_preserve_incomplete_headers_and_use_the_other_segment() {
    for partial in ["", "FastEdit log v1 "] {
        let b = Sandbox::new();
        let log = b.0.join("FastEdit").join("Logs");
        let error = crate::diagnostics::example(false);
        diagnostic_at(&b.0, &error).unwrap();
        let first = log.join(error.name());
        let second = log.join(format!("more-{}", error.name()));
        fs::write(&first, partial).unwrap();
        diagnostic_at(&b.0, &error).unwrap();
        assert_eq!(fs::read_to_string(&first).unwrap(), partial);
        assert!(fs::read_to_string(&second).unwrap().ends_with(&error.line()));
        fs::write(&second, partial).unwrap();
        assert!(diagnostic_at(&b.0, &error).is_err());
        for path in [first, second] {
            assert_eq!(fs::read_to_string(path).unwrap(), partial);
        }
    }
}

#[test]
fn diagnostics_fall_back_on_full_or_busy_segments_and_never_replace_them() {
    for busy in [false, true] {
        let b = Sandbox::new();
        let error = crate::diagnostics::example(false);
        diagnostic_at(&b.0, &error).unwrap();
        let log = b.0.join("FastEdit").join("Logs");
        let first = log.join(error.name());
        let second = log.join(format!("more-{}", error.name()));
        let mut original = fs::read(&first).unwrap();
        if !busy {
            original.resize(LOG_LIMIT as usize, b'\n');
            fs::write(&first, &original).unwrap();
        }
        let lock = |path: &Path| OpenOptions::new().read(true).share_mode(0).open(path).unwrap();
        let held = busy.then(|| lock(&first));
        diagnostic_at(&b.0, &error).unwrap();
        let overflow = fs::read(&second).unwrap();
        assert!(overflow.ends_with(error.line().as_bytes()));
        let both = lock(&second);
        assert!(diagnostic_at(&b.0, &error).is_err());
        drop((held, both));
        assert_eq!(fs::read(&first).unwrap(), original);
        assert_eq!(fs::read(&second).unwrap(), overflow);
    }
}

#[test]
fn diagnostics_refuse_redirected_roots_and_subdirectories() {
    for parent in [true, false] {
        let b = Sandbox::new();
        let outside = b.0.join("outside");
        let root = b.0.join("FastEdit");
        fs::create_dir(&outside).unwrap();
        if parent {
            junction(&root, &outside);
        } else {
            fs::create_dir(&root).unwrap();
            junction(&root.join("Logs"), &outside);
        }
        assert!(diagnostic_at(&b.0, &crate::diagnostics::example(false)).is_err());
        assert_eq!(fs::read_dir(outside).unwrap().count(), 0);
    }
}

#[test]
fn an_interrupted_crash_report_cannot_occupy_the_first_report_name() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let root = b.0.join("FastEdit");
    for point in [Point::Sync, Point::BeforeRename] {
        let error = fail_at(point, 112, || crash_at(&b.0, "partial.rs:1")).unwrap_err();
        assert_eq!(error.raw_os_error(), Some(112));
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);
    }
    crash_at(&b.0, "complete.rs:2").unwrap();
    assert!(crash_at(&b.0, "next.rs:3").is_err());
    assert_eq!(fs::read_dir(&root).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(root.join("crash.txt")).unwrap(),
        format!("FastEdit {}\ncomplete.rs:2\n", env!("CARGO_PKG_VERSION")));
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
        run_posted(&mut a, |a| a.can_change_backup() && a.tab().buf.wanted().is_none());
        a
    };
    let mut a = start();
    a.open_file(path.clone());
    run_posted(&mut a, |a| a.tab().buf.wanted().is_none() && a.can_change_format());
    a.change_format(Action::Rewrite(Target::Encoding { enc: Enc::Utf16Le, bom: true }));
    run_posted(&mut a, |a| !a.tab().buf.converting());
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
fn retiring_a_draft_matches_the_same_saved_version_across_path_spellings() {
    use fastedit_core::{session::FileState, Enc};
    let b = Sandbox::new();
    let mut store = b.store();
    let mut old = session(1);
    old.tabs[0].stamp = Some(FileState { len: 5, modified: 3, ..Default::default() });
    old.tabs[0].digest = Some([7; 32]);
    old.tabs[0].enc = Some(Enc::Utf16Be);
    old.tabs[0].backup = Some([1; 16]);
    old.tabs[0].previous_backup = Some([2; 16]);
    old.tabs[0].confirm_original = true;
    old.tabs[0].encrypt_next = true;
    store.write_session(&old).unwrap();
    let mut current = session(1);
    current.tabs[0].path = Some("c:/TESTS/File-1.txt".into());
    current.tabs[0].stamp = old.tabs[0].stamp;
    current.tabs[0].digest = old.tabs[0].digest;
    current.tabs[0].enc = Some(Enc::Windows1252);
    store.write_session(&current).unwrap();
    store.forget_old_drafts().unwrap();
    old.tabs[0].backup = None;
    old.tabs[0].previous_backup = None;
    old.tabs[0].encrypt_next = false;
    old.tabs[0].enc = current.tabs[0].enc;
    assert_eq!(store.generations().unwrap(), [old, current]);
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
fn a_disappearing_generation_cannot_be_acknowledged_as_a_duplicate_or_overwritten() {
    for remove_both in [false, true] {
        let b = Sandbox::new();
        let mut store = b.store();
        store.write_session(&session(1)).unwrap();
        store.write_session(&session(2)).unwrap();
        let [old, latest] = SLOTS.map(|name| b.dir().join(name));
        fs::remove_file(&latest).unwrap();
        if remove_both {
            fs::remove_file(&old).unwrap();
        }
        let before = fs::read(&old).ok();
        assert!(store.write_session(&session(1)).is_err());
        assert!(store.write_session(&session(3)).is_err());
        assert_eq!(store.generation, Some(2));
        assert_eq!(fs::read(&old).ok(), before);
        assert!(!latest.try_exists().unwrap());
        assert!(b.archived().is_empty());
        // An explicit reload establishes a new observation.
        store.load();
        store.write_session(&session(3)).unwrap();
        assert_eq!(store.load().session, session(3));
    }
}

#[test]
fn the_log_budget_includes_the_initial_header_and_cannot_wrap() {
    assert!(fits_log(0, 17, LOG_LIMIT - 17));
    assert!(!fits_log(0, 17, LOG_LIMIT - 16));
    assert!(fits_log(LOG_LIMIT - 1, 0, 1));
    assert!(!fits_log(0, 0, LOG_LIMIT + 1));
    assert!(!fits_log(u64::MAX, 1, 1));
    assert!(!fits_log(0, u64::MAX, 1));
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
    assert_eq!(store.generations().unwrap().len(), 2);
    assert!(matches!(store.archived().unwrap()[..], [(_, None)]));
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
    assert_eq!(reopened.generations().unwrap(), [session(1), session(2)]);
    assert_eq!(reopened.archived().unwrap().len(), 2);
    assert!(reopened.load().notice.contains("2 份"));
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
fn refusing_invalid_settings_preserves_the_explicit_privacy_choices_on_disk() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.load();
    let settings = Settings { recent: false, backup: false, ..Default::default() };
    store.write_settings(&settings).unwrap();
    let path = b.dir().join(SETTINGS);
    let before = fs::read(&path).unwrap();
    for font_size in [7, 41, u32::MAX] {
        let error = store.write_settings(&Settings { font_size, ..settings }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(store.load().settings, settings);
    }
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
fn a_lost_reply_keeps_the_new_settings_and_both_session_generations() {
    lost_reply(false);
    lost_reply(true);
}

fn lost_reply(alternate: bool) {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut s = b.store();
    if alternate {
        alternate_case(&mut s.folder.expected);
    }
    s.write_session(&session(1)).unwrap();
    s.write_session(&session(2)).unwrap();
    s.write_settings(&Settings::default()).unwrap();
    let next = Settings { font_size: 22, ..Default::default() };
    let snapshot = || [SLOTS[0], SLOTS[1], SETTINGS].map(|name| fs::read(b.dir().join(name)).unwrap());
    let before = snapshot();
    for point in [Point::Sync, Point::BeforeRename] {
        assert!(fail_at(point, 112, || s.write_session(&session(3))).is_err_and(|e| e.raw_os_error() == Some(112)));
        assert!(fail_at(point, 112, || s.write_settings(&next)).is_err_and(|e| e.raw_os_error() == Some(112)));
        assert_eq!(snapshot(), before);
        assert_eq!(fs::read_dir(b.dir()).unwrap().count(), 4);
    }
    let lost = |e: io::Error| e.raw_os_error() == Some(64);
    assert!(fail_at(Point::AfterRename, 64, || s.write_session(&session(3))).is_err_and(lost));
    assert!(fail_at(Point::AfterRename, 64, || s.write_settings(&next)).is_err_and(lost));
    // Never overwrite or collect using the unconfirmed in-memory state.
    assert!(s.generations().is_err());
    assert!(s.write_settings(&Settings::default()).is_err());
    assert_eq!(snapshot(), [session(3).encode_generation(3).unwrap(), before[1].clone(), next.encode()]);
    assert_eq!(fs::read_dir(b.dir()).unwrap().count(), 4);
    drop(s);
    let mut s = b.store();
    let loaded = s.load();
    assert!(loaded.warning.is_empty());
    assert_eq!(loaded.session, session(3));
    assert_eq!(loaded.settings, next);
    assert_eq!(s.generations().unwrap(), [session(3), session(2)]);
    s.write_session(&session(4)).unwrap();
    assert_eq!(s.generations().unwrap(), [session(3), session(4)]);
    s.write_settings(&Settings::default()).unwrap();
    assert_eq!(fs::read(b.dir().join(SETTINGS)).unwrap(), Settings::default().encode());
}

// Only adjust the comparison value, never the path used to open a file.
pub(super) fn alternate_case(path: &mut PathBuf) {
    let original = path.clone();
    path.set_file_name(original.file_name().unwrap().to_ascii_uppercase());
    assert!(same_path(path, &original));
    assert_ne!(path.as_os_str(), original.as_os_str());
}

#[test]
fn a_collision_cleans_only_the_observed_temporary_name() {
    let b = Sandbox::new();
    let mut s = b.store();
    s.write_settings(&Settings::default()).unwrap();
    let before = fs::read(b.dir().join(SETTINGS)).unwrap();
    // A pinned directory can have a different spelling from the expected one.
    alternate_case(&mut s.folder.expected);
    let collision = s.publish(SETTINGS, vec![], |file| file.write_all(b"other"), || Ok(false));
    assert_eq!(collision.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read(b.dir().join(SETTINGS)).unwrap(), before);
    let mut names: Vec<_> = fs::read_dir(b.dir()).unwrap().map(|e| e.unwrap().file_name()).collect();
    names.sort();
    assert_eq!(names, [LOCK, SETTINGS]);
}

#[test]
fn rename_errors_distinguish_locks_collisions_and_other_hresult_values() {
    use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, ERROR_LOCK_VIOLATION};
    for code in [ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION, ERROR_FILE_EXISTS, ERROR_ALREADY_EXISTS] {
        let error = win32_error(code.into());
        assert_eq!(error.raw_os_error(), Some(code.0 as i32));
        assert_eq!(error.kind() == io::ErrorKind::AlreadyExists, matches!(code, ERROR_FILE_EXISTS | ERROR_ALREADY_EXISTS));
    }
    // A different facility, extra flags, a zero code or a success must
    // not be interpreted as a failed Win32 operation.
    for value in [0x8004_0020u32, 0xd007_0020, 0x8007_0000, 0x0007_0020] {
        let hr = windows::core::HRESULT(value as i32);
        assert_eq!(win32_error(hr.into()).raw_os_error(), Some(hr.0));
    }
}

#[test]
fn rename_preserves_both_files_on_a_collision_or_lock() {
    let b = Sandbox::new();
    let from = b.0.join("writing");
    let to = b.0.join("existing");
    fs::write(&from, b"complete").unwrap();
    fs::write(&to, b"original").unwrap();
    let file = OpenOptions::new().access_mode((FILE_GENERIC_READ | DELETE).0).share_mode(0).open(&from).unwrap();
    let collision = rename(&file, &to, false).unwrap_err();
    assert_eq!(collision.kind(), io::ErrorKind::AlreadyExists, "{collision:?}");
    assert_eq!(fs::read(&to).unwrap(), b"original");
    let lock = OpenOptions::new().read(true).share_mode(0).open(&to).unwrap();
    let conflict = rename(&file, &to, true).unwrap_err();
    assert!(matches!(conflict.raw_os_error(), Some(5 | 32 | 33)), "{conflict:?}");
    drop(lock);
    drop(file);
    assert_eq!(fs::read(&from).unwrap(), b"complete");
    assert_eq!(fs::read(&to).unwrap(), b"original");
}

#[test]
fn an_unchanged_session_still_respects_the_claim_without_rotating() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&session(1)).unwrap();
    store.write_session(&session(2)).unwrap();
    let snapshot = || SLOTS.map(|name| fs::read(b.dir().join(name)).unwrap());
    let before = snapshot();
    for reject in [true, false] {
        let mut called = false;
        let result = store.write_if(&session(2), &Default::default(), || {
            called = true;
            if reject { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
        });
        assert!(called && !store.unsure());
        assert_eq!(result.err().map(|e| e.kind()), reject.then_some(io::ErrorKind::TimedOut));
        assert_eq!(snapshot(), before);
        assert!(b.archived().is_empty());
    }
}

#[test]
fn a_withdrawn_move_cannot_rotate_or_archive_a_session() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&session(1)).unwrap();
    store.write_session(&session(2)).unwrap();
    let snapshot = || SLOTS.map(|name| fs::read(b.dir().join(name)).unwrap());
    for damaged in [false, true] {
        if damaged {
            // Even archiving the older slot must wait for the claim.
            fs::write(b.dir().join(SLOTS[0]), b"broken").unwrap();
        }
        let before = snapshot();
        let mut attempted = false;
        let result = store.write_if(&session(3), &Default::default(), || {
            attempted = true;
            Err(io::ErrorKind::TimedOut.into())
        });
        assert!(attempted && result.is_err_and(|e| e.kind() == io::ErrorKind::TimedOut));
        assert!(!store.unsure());
        assert_eq!(snapshot(), before);
        assert!(b.archived().is_empty());
        assert_eq!(fs::read_dir(b.dir()).unwrap().count(), 3);
    }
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
        vec![],
        |partial| {
            partial.write_all(&replacement[..8])?;
            Err(io::ErrorKind::StorageFull.into())
        },
        || panic!("cannot publish a partial file"),
    );
    assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::StorageFull));
    assert_eq!(snapshot(), before);
    // If the destination unexpectedly exists the no-replace rename fails.
    assert!(store.publish(SLOTS[0], vec![], |f| f.write_all(&replacement), || Ok(false)).is_err());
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

#[test]
fn only_the_unanswered_publication_itself_is_adopted() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut s = b.store();
    s.write_session(&session(1)).unwrap();
    s.write_session(&session(2)).unwrap();
    assert!(fail_at(Point::Published, 64, || s.write_session(&session(3))).is_err());
    assert!(s.unsure());
    let slot = b.dir().join(SLOTS[0]);
    let sent = fs::read(&slot).unwrap();
    // The next number with other content is somebody else's.
    fs::write(&slot, session(9).encode_generation(3).unwrap()).unwrap();
    assert!(s.write_session(&session(4)).is_err());
    assert!(!s.unsure());
    // So is the same content under a later number.
    fs::write(&slot, session(3).encode_generation(4).unwrap()).unwrap();
    assert!(s.write_session(&session(4)).is_err());
    fs::write(&slot, sent).unwrap();
    s.write_session(&session(4)).unwrap();
    assert_eq!(s.generations().unwrap(), [session(3), session(4)]);
    // A definite failure says so.
    assert!(fail_at(Point::BeforeRename, 112, || s.write_session(&session(5))).is_err());
    assert!(!s.unsure());
}

#[test]
fn a_lost_settings_reply_never_permits_an_implicit_retry_or_replaces_an_external_edit() {
    use crate::files::interruption::{fail_at, Point};
    for existing in [false, true] {
        let b = Sandbox::new();
        let mut store = b.store();
        store.load();
        if existing {
            store.write_settings(&Settings::default()).unwrap();
        }
        let sent = Settings { backup: false, font_size: 21, ..Default::default() };
        let changed = Settings { recent: false, ..sent };
        let path = b.dir().join(SETTINGS);
        assert!(fail_at(Point::AfterRename, 64, || store.write_settings(&sent)).is_err());
        assert!(!store.needs_settings());
        for retry in [sent, changed] {
            assert!(store.write_settings(&retry).is_err());
            assert_eq!(fs::read(&path).unwrap(), sent.encode());
        }
        // A rollback is not a reply from the lost publisher either.
        if existing {
            fs::write(&path, Settings::default().encode()).unwrap();
        } else {
            fs::remove_file(&path).unwrap();
        }
        assert!(store.write_settings(&sent).is_err());
        assert_eq!(path.exists(), existing);
        fs::write(&path, changed.encode()).unwrap();
        assert!(store.write_settings(&sent).is_err());
        assert_eq!(fs::read(&path).unwrap(), changed.encode());
        assert_eq!(store.load().settings, changed);
        assert!(!store.needs_settings());
        store.write_settings(&sent).unwrap();
        assert_eq!(fs::read(&path).unwrap(), sent.encode());
    }
}

#[test]
fn clearing_a_mixed_archive_only_rewrites_identifiable_records() {
    let b = Sandbox::new();
    let mut store = b.store();
    let old = session(71);
    let bytes = old.encode_generation(19).unwrap();
    let archive = || b.dir().join(format!("session.1.{}.bad", unique()));
    let (broken, valid) = (archive(), archive());
    let unknown = b.dir().join("unrelated.bad");
    fs::write(&broken, b"broken").unwrap();
    fs::write(&unknown, &bytes).unwrap();
    fs::write(&valid, &bytes).unwrap();
    store.write_session(&session(3)).unwrap();
    let after_clear = session(4);
    store.write_session(&after_clear).unwrap();
    let notice = store.forget_old_recent().unwrap().unwrap();
    assert!(notice.contains("最近檔案") && notice.contains("2 份"), "{notice}");
    assert_eq!(fs::read(&broken).unwrap(), b"broken");
    assert_eq!(fs::read(&unknown).unwrap(), bytes);
    let mut cleared = old;
    cleared.recent.clear();
    assert_eq!(fs::read(&valid).unwrap(), cleared.encode_generation(19).unwrap());
    let mut fallback = session(3);
    fallback.recent.clear();
    assert_eq!(store.generations().unwrap(), [fallback, after_clear]);
}

#[test]
fn a_busy_linked_or_interrupted_archive_keeps_its_original_and_can_be_retried() {
    use crate::files::interruption::{fail_at, Point};
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&Session::default()).unwrap();
    let path = b.dir().join(format!("session.0.{}.bad", unique()));
    let alias = b.0.join("other");
    let mut saved = session(8);
    let bytes = saved.encode_generation(4).unwrap();
    fs::write(&path, &bytes).unwrap();
    fs::hard_link(&path, &alias).unwrap();
    assert!(store.forget_old_recent().is_err());
    assert_eq!(fs::read(&alias).unwrap(), bytes);
    fs::remove_file(&alias).unwrap();
    let held = OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    assert!(store.forget_old_recent().is_err());
    drop(held);
    for point in [Point::Sync, Point::Recheck, Point::BeforeRename] {
        assert!(fail_at(point, 112, || store.forget_old_recent()).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        assert_eq!(b.archived().len(), 1);
    }
    assert!(fail_at(Point::AfterRename, 64, || store.forget_old_recent()).is_err());
    assert!(store.forget_old_recent().unwrap().is_none());
    saved.recent.clear();
    assert_eq!(fs::read(&path).unwrap(), saved.encode_generation(4).unwrap());
}

#[test]
fn individual_encryption_survives_settings_both_slots_and_archive_cleanup() {
    use crate::files::interruption::{fail_at, Point};
    use crate::session::tests::encrypt_fixture;
    let b = Sandbox::new();
    let mut store = b.store();
    store.load();
    store.write_settings(&Settings::default()).unwrap();
    store.write_session(&session(1)).unwrap();
    let settings = b.dir().join(SETTINGS);
    let slots = SLOTS.map(|name| b.dir().join(name));
    let archive = b.dir().join(format!("session.1.{}.bad", unique()));
    fs::write(&archive, session(9).encode_generation(7).unwrap()).unwrap();
    for path in [&settings, &slots[0], &archive] {
        if !encrypt_fixture(path) {
            eprintln!("EFS unavailable on the test volume");
            return;
        }
    }
    let preferences = Settings { recent: false, font_size: 19, ..Default::default() };
    let before = fs::read(&settings).unwrap();
    assert!(fail_at(Point::Encrypt, 5, || store.write_settings(&preferences)).is_err());
    assert_eq!(fs::read(&settings).unwrap(), before);
    store.write_settings(&preferences).unwrap();
    store.write_session(&session(2)).unwrap();
    store.write_session(&session(3)).unwrap();
    assert_eq!(store.forget_old_recent().unwrap(), None);
    let mut older = session(2);
    older.recent.clear();
    let mut archived = session(9);
    archived.recent.clear();
    assert_eq!(fs::read(&archive).unwrap(), archived.encode_generation(7).unwrap());
    assert_eq!(store.generations().unwrap(), [session(3), older]);
    for path in [&settings, &slots[0], &slots[1], &archive] {
        assert!(super::super::Stamp::of_path(path).unwrap().encrypted);
    }
    drop(store);
    let loaded = b.store().load();
    assert_eq!(loaded.settings, preferences);
    assert_eq!(loaded.session, session(3));
}

#[test]
fn private_publications_never_discard_a_custom_access_list_or_an_extra_stream() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.load();
    store.write_settings(&Settings::default()).unwrap();
    let settings = b.dir().join(SETTINGS);
    let old = fs::read(&settings).unwrap();
    let archive = b.dir().join(format!("session.0.{}.bad", unique()));
    let archived = session(5).encode_generation(8).unwrap();
    fs::write(&archive, &archived).unwrap();
    for path in [&settings, &archive] {
        let file = OpenOptions::new().access_mode((READ_CONTROL | WRITE_DAC).0).open(path).unwrap();
        crate::files::access::Descriptor::private().unwrap().copy_to(&file, false).unwrap();
    }
    let access = crate::files::access_list(&settings).unwrap();
    assert!(store.write_settings(&Settings { backup: false, ..Default::default() }).is_err());
    assert_eq!(fs::read(&settings).unwrap(), old);
    assert_eq!(crate::files::access_list(&settings).unwrap(), access);
    store.write_session(&session(1)).unwrap();
    store.write_session(&session(2)).unwrap();
    for _ in 0..2 {
        let warning = store.forget_old_recent().unwrap().unwrap();
        assert!(warning.contains("人工") && warning.contains("最近檔案"));
        assert_eq!(fs::read(&archive).unwrap(), archived);
    }
    let target = b.dir().join(SLOTS[0]);
    let mut stream = target.as_os_str().to_owned();
    stream.push(":note");
    fs::write(&stream, b"kept").unwrap();
    let before = SLOTS.map(|n| fs::read(b.dir().join(n)).unwrap());
    assert!(store.write_session(&session(3)).is_err());
    assert_eq!(SLOTS.map(|n| fs::read(b.dir().join(n)).unwrap()), before);
    assert_eq!(fs::read(stream).unwrap(), b"kept");
}

#[test]
fn a_private_archive_with_extra_streams_is_never_silently_replaced() {
    let b = Sandbox::new();
    let mut store = b.store();
    store.write_session(&Session::default()).unwrap();
    let path = b.dir().join(format!("session.0.{}.bad", unique()));
    let bytes = session(1).encode_generation(8).unwrap();
    fs::write(&path, &bytes).unwrap();
    let mut stream = path.as_os_str().to_owned();
    stream.push(":evidence");
    fs::write(&stream, b"kept").unwrap();
    for _ in 0..2 {
        let warning = store.forget_old_recent().unwrap().unwrap();
        assert!(warning.contains("人工") && warning.contains("最近檔案"));
        assert!(warning.contains(&b.dir().display().to_string()));
    }
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(fs::read(&stream).unwrap(), b"kept");
}
