//! Kill a real writer during backup, session rotation or collection. The reader
//! must recover both published slots, including the last acknowledged draft.
use super::{spelling, Document, Enc, Entry, Session, Snapshot, Source, Stamp, Store};
use crate::files;
use crate::files::store::{backup::Id, FOLDER, LOCK, SLOTS};
use fastedit_core::{Access, EditKind};
use std::collections::hash_map::RandomState;
use std::fs::{self, File, OpenOptions};
use std::hash::BuildHasher;
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{atomic::AtomicBool, Arc};
use std::time::{Duration, Instant};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES,
    FILE_SHARE_READ, FILE_SHARE_WRITE,
};

const WRITER: &str = "FASTEDIT_TEST_BACKUP_WRITER";
const ARGS: [&str; 3] = ["--exact", "session::crash::recover_after_100_forced_exits", "--test-threads=1"];
const ORIGINAL: &[u8] = b"first line\r\nlast line\r\n";

fn pin(path: &Path) -> File {
    let dir = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)
        .unwrap();
    let meta = dir.metadata().unwrap();
    assert!(meta.is_dir() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
    dir
}

fn draft(run: u64, generation: u64) -> Vec<u8> {
    format!("{run:016x} 第 {generation} 版 🌱\r\n").repeat(8192).into_bytes()
}

fn second_tab(run: u64) -> Vec<u8> {
    format!("untitled {run:016x}").into_bytes()
}

fn record(path: &Path, stamp: Stamp, generation: u64, id: Id, previous_backup: Option<Id>, other: Id) -> Session {
    let tab = Entry {
        path: Some(spelling(path).unwrap()),
        stamp: Some(stamp.into()),
        crlf: true,
        enc: Some(Enc::Utf8),
        caret: generation,
        backup: Some(id),
        previous_backup,
        ..Entry::default()
    };
    let other = Entry {
        backup: Some(other),
        enc: Some(Enc::Utf8),
        untitled: 1,
        ..Default::default()
    };
    Session { tabs: vec![tab, other], ..Session::default() }
}

// Only a numeric nonce crosses the pipe. Never accept a path, reuse a store,
// or touch a profile, even if this test is launched with a forged environment.
fn writer(target: &Path) {
    assert!(std::env::args_os().skip(1).eq(ARGS));
    let mut nonce = [0; 8];
    io::stdin().read_exact(&mut nonce).unwrap();
    let run = u64::from_le_bytes(nonce);
    let root = target.join(format!("crash-{run:016x}"));
    let _root = pin(&root);
    let base = root.join("writer");
    fs::create_dir(&base).unwrap();
    let _base = pin(&base);
    let path = base.join("original.txt");
    File::create_new(&path).unwrap().write_all(ORIGINAL).unwrap();
    if run % 3 == 2 {
        // Include cleanup after protected publication where EFS is
        // available. Windows CI requires the encrypted case.
        super::tests::encrypt_fixture(&path);
    }
    let stamp = Stamp::of_path(&path).unwrap();
    let mut store = Store::at(base.clone()).unwrap();
    let source = Source::from_bytes(ORIGINAL.to_vec(), Enc::Utf8);
    let gate = |generation, stage| {
        if generation == 3 && run % 3 == stage {
            File::create_new(root.join("ready")).unwrap();
            let mut go = [0];
            io::stdin().read_exact(&mut go).unwrap();
            assert_eq!(go, [1]);
        }
    };
    // Both generations share an unselected draft. Retiring an older
    // revision of the first tab must never also retire this one.
    let other = Source::from_bytes(second_tab(run), Enc::Utf8);
    let stable = store.write_backup(&Snapshot::from_source(other.clone(), Enc::Utf8), &other, false, None).unwrap();
    let mut previous = None;
    for generation in 1..=3 {
        let mut doc = Document::new(Snapshot::from_source(source.clone(), Enc::Utf8));
        doc.edit(0, 0, &draft(run, generation), 0, EditKind::Single);
        gate(generation, 0);
        let saved = store.write_backup(doc.snapshot(), &source, stamp.encrypted, None).unwrap();
        // The first group can only leave an orphaned draft, even if the
        // scheduler lets the entire backup finish before the kill.
        if generation == 3 && run.is_multiple_of(3) {
            break;
        }
        gate(generation, 1);
        store.write_session(&record(&path, stamp, generation, saved.id, previous, stable.id)).unwrap();
        previous = Some(saved.id);
        gate(generation, 2);
        store.clean_backups().unwrap();
    }
    // Never outrun the oracle by publishing a fourth generation. An orphaned
    // writer exits as soon as its parent closes the pipe.
    assert_eq!(io::stdin().read(&mut [0]).unwrap(), 0);
}

struct Writer(Child);

impl Drop for Writer {
    fn drop(&mut self) {
        // Also reap our own child on a failed assertion or handshake timeout.
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn interrupt(root: &Path, run: u64, delay: Duration) -> (Stamp, Session) {
    let mut writer = Writer(
        Command::new(std::env::current_exe().unwrap())
            .args(ARGS)
            .env(WRITER, "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let child = &mut writer.0;
    let mut input = child.stdin.take().unwrap();
    input.write_all(&run.to_le_bytes()).unwrap();
    let start = Instant::now();
    let ready = root.join("ready");
    while !ready.try_exists().unwrap() {
        assert_eq!(child.try_wait().unwrap(), None, "writer exited before publishing");
        assert!(start.elapsed() < Duration::from_secs(20), "writer handshake timed out");
        std::thread::sleep(Duration::from_millis(2));
    }
    let base = root.join("writer");
    let stamp = Stamp::of_path(&base.join("original.txt")).unwrap();
    let slot = base.join("FastEdit").join(FOLDER).join(SLOTS[1]);
    let (n, acknowledged) = Session::decode_generation(&fs::read(slot).unwrap()).unwrap();
    assert_eq!(n, 2);
    input.write_all(&[1]).unwrap();
    // Keep sub-millisecond samples even on a coarse system sleep timer.
    let released = Instant::now();
    while released.elapsed() < delay {
        std::thread::yield_now();
    }
    assert!(child.try_wait().unwrap().is_none());
    child.kill().unwrap();
    assert_eq!(child.wait().unwrap().code(), Some(1));
    (stamp, acknowledged)
}

fn recover(base: &Path, run: u64, stamp: Stamp, acknowledged: &Session) -> [Id; 3] {
    let path = base.join("original.txt");
    let mut store = Store::at(base.to_owned()).unwrap();
    let loaded = store.load();
    assert!(loaded.warning.is_empty(), "{}", loaded.warning);
    let Ok(slots): Result<[Session; 2], _> = store.generations().unwrap().try_into() else {
        panic!("need both generations");
    };
    assert!(&slots[1] == acknowledged, "lost the acknowledged session");
    let latest = loaded.session.tabs[0].caret;
    match run % 3 {
        0 => assert_eq!(latest, 2, "a draft is not a published session"),
        1 => assert!(matches!(latest, 2 | 3)),
        _ => assert_eq!(latest, 3, "publication completed before the handshake"),
    }
    assert!(loaded.session == slots[usize::from(latest == 2)], "restored the wrong generation");
    store.clean_backups().unwrap();
    let stable = acknowledged.tabs[1].backup.unwrap();
    let other = store.read_backup(stable, Enc::Utf8, false, &AtomicBool::new(false), Arc::new(|| {})).unwrap();
    assert_eq!(other.snap.read(0, other.snap.len(), Access::Block).unwrap(), second_tab(run));
    let current = slots[usize::from(latest == 2)].tabs[0].previous_backup;
    assert_eq!(current, slots[usize::from(latest == 3)].tabs[0].backup);
    for (session, n) in slots.iter().zip([if latest == 2 { 1 } else { 3 }, 2]) {
        let id = session.tabs[0].backup.unwrap();
        let previous = session.tabs[0].previous_backup;
        assert_eq!(previous.is_some(), n > 1);
        assert!(session == &record(&path, stamp, n, id, previous, stable), "wrong metadata in generation {n}");
        let recovered = store.read_backup(id, Enc::Utf8, stamp.encrypted, &AtomicBool::new(false), Arc::new(|| {})).unwrap();
        let mut expected = draft(run, n);
        expected.extend_from_slice(ORIGINAL);
        assert_eq!(recovered.saved.id, id);
        assert!(!stamp.encrypted || recovered.saved.encrypted);
        assert_eq!(recovered.source.len(), expected.len() as u64);
        assert_eq!(recovered.snap.enc, Enc::Utf8);
        assert_eq!(recovered.snap.len(), expected.len() as u64);
        let bytes = recovered.snap.read(0, recovered.snap.len(), Access::Block).unwrap();
        assert!(bytes == expected, "partial or mixed draft in generation {n}");
    }
    assert_eq!(Stamp::of_path(&path).unwrap(), stamp);
    assert!(fs::read(path).unwrap() == ORIGINAL);
    [slots[0].tabs[0].backup.unwrap(), slots[1].tabs[0].backup.unwrap(), stable]
}

// Never recurse or delete an unexpected entry. Pin each directory until its
// contents have been removed and delete the original only by verified handle.
fn cleanup(root: &Path, stamp: Stamp, ids: [Id; 3]) {
    let base = root.join("writer");
    let app = base.join("FastEdit");
    let state = app.join(FOLDER);
    let drafts = state.join("backups");
    let pins = [&base, &app, &state, &drafts].map(|p| pin(p));
    let remove = |path: &Path, expected: Option<Stamp>| {
        let file = OpenOptions::new()
            .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
            .share_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
            .open(path)
            .unwrap();
        let m = file.metadata().unwrap();
        assert!(m.is_file() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0);
        if let Some(expected) = expected {
            assert_ne!(expected.id.1, 0);
            assert_eq!(Stamp::of(&file).unwrap(), expected);
        }
        files::delete(&file).unwrap();
    };
    for id in ids {
        remove(&drafts.join(format!("{:032x}.draft", u128::from_be_bytes(id))), None);
    }
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
    // A kill before the first header may leave an unidentifiable staging file.
    // Every fully published orphan must already have been collected by Store.
    for file in fs::read_dir(&drafts).unwrap() {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        let id = name.strip_suffix(".draft.part").expect("unexpected leftover draft");
        assert!(id.len() == 32 && hex(id));
        remove(&file.path(), None);
    }
    for file in fs::read_dir(&state).unwrap() {
        let file = file.unwrap();
        let name = file.file_name().into_string().unwrap();
        if name == "backups" {
            continue;
        }
        if name != LOCK && !SLOTS.contains(&name.as_str()) {
            let prefix = name.strip_suffix(".tmp").unwrap();
            assert_eq!(prefix.split('-').count(), 3);
            assert!(prefix.split('-').all(hex));
            // As for drafts: nothing partial survives a kill. Either the
            // file was still empty, or it was complete and not yet renamed.
            let left = fs::read(file.path()).unwrap();
            assert!(left.is_empty() || Session::decode_generation(&left).is_ok(), "partial {name}");
        }
        remove(&file.path(), None);
    }
    remove(&base.join("original.txt"), Some(stamp));
    remove(&root.join("ready"), None);
    for (dir, held) in [base, app, state, drafts].into_iter().zip(pins).rev() {
        drop(held);
        fs::remove_dir(dir).unwrap();
    }
}

#[test]
fn recover_after_100_forced_exits() {
    let target = crate::session::tests::test_root();
    let _target = pin(&target);
    if let Some(mode) = std::env::var_os(WRITER) {
        assert_eq!(mode, "1");
        return writer(&target);
    }
    let rng = RandomState::new();
    for round in 0..100u64 {
        let run = (rng.hash_one(round) >> 2) * 3 + round % 3;
        let root = target.join(format!("crash-{run:016x}"));
        fs::create_dir(&root).unwrap();
        let held = pin(&root);
        // Sample short writes as well as slower flushes in each phase.
        let window = [125, 1_000, 8_000][(round / 3 % 3) as usize];
        let delay = Duration::from_micros(rng.hash_one(run) % window);
        let (stamp, acknowledged) = interrupt(&root, run, delay);
        let ids = recover(&root.join("writer"), run, stamp, &acknowledged);
        cleanup(&root, stamp, ids);
        drop(held);
        fs::remove_dir(root).unwrap();
    }
}
