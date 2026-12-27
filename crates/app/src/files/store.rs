//! Per-user session and preferences. Only the worker that holds the lease
//! may restore, publish or inspect backup references. Other windows skip it.
pub mod backup;

use super::{delete, spare, disk_path, local_app_data, private_path, real_path, regular, same_path, unique, wide, PendingFile};
use fastedit_core::{
    session::{self, Session},
    settings::{self, Settings},
};
use std::cell::{Cell, RefCell};
use std::ffi::OsString;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SHARING_VIOLATION, HANDLE, WIN32_ERROR};
use windows::Win32::Storage::FileSystem::*;

pub const FOLDER: &str = "state";
pub const LOCK: &str = "session.lock";
pub const SLOTS: [&str; 2] = ["session.0", "session.1"];
pub const SETTINGS: &str = "settings.txt";
/// Held by every window that has no part in the session. Nothing is written to it.
const SEPARATE: &str = "separate.lock";

/// Marks a separate window as running until the handle goes, which Windows
/// sees to even after a crash.
pub fn mark_separate() -> io::Result<File> {
    mark_separate_at(&local_app_data()?)
}

fn mark_separate_at(base: &Path) -> io::Result<File> {
    let folder = PrivateFolder::open(&local_base(base)?, FOLDER, true)?;
    let mut o = options();
    o.read(true).write(true).create(true).truncate(false).share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0);
    let mut tries = 0;
    let file = loop {
        match o.open(folder.path.join(SEPARATE)) {
            // A query holds it alone for an instant.
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) && tries < 40 => tries += 1,
            r => break r?,
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    check_file(&file, &folder.expected.join(SEPARATE))?;
    Ok(file)
}

/// Whether a separate window may be running. Creates nothing.
pub fn separate_running() -> bool {
    local_app_data().map_or(true, |base| separate_running_at(&base))
}

fn separate_running_at(base: &Path) -> bool {
    let absent = |e: &io::Error| e.kind() == io::ErrorKind::NotFound;
    let folder = match local_base(base).and_then(|b| PrivateFolder::open(&b, FOLDER, false)) {
        Ok(folder) => folder,
        Err(e) => return !absent(&e),
    };
    options().read(true).share_mode(FILE_SHARE_NONE.0).open(folder.path.join(SEPARATE)).is_err_and(|e| !absent(&e))
}

/// Without a main window: whether files may be open or hold drafts all the
/// same. The session is not read.
pub fn may_be_in_use() -> bool {
    local_app_data().map_or(true, |base| may_be_in_use_at(&base))
}

fn may_be_in_use_at(base: &Path) -> bool {
    let state = base.join("FastEdit").join(FOLDER);
    let saved = SLOTS
        .iter()
        .any(|name| fs::symlink_metadata(state.join(name)).map_or_else(|e| e.kind() != io::ErrorKind::NotFound, |_| true));
    saved || separate_running_at(base)
}

#[cfg(test)]
#[test]
fn closed_is_certain_only_without_a_session_or_a_separate_window() -> io::Result<()> {
    let base = crate::session::tests::Area::new();
    let state = base.0.join("FastEdit").join(FOLDER);
    assert!(!may_be_in_use_at(&base.0));
    assert!(!state.exists());
    let first = mark_separate_at(&base.0)?;
    let second = mark_separate_at(&base.0)?;
    assert!(may_be_in_use_at(&base.0) && separate_running_at(&base.0));
    drop(first);
    assert!(separate_running_at(&base.0));
    drop(second);
    assert!(!may_be_in_use_at(&base.0));
    // The marker does not stand in the way of the session.
    let _mark = mark_separate_at(&base.0)?;
    let mut store = Store::at(base.0.clone())?;
    assert!(store.load().warning.is_empty());
    store.write_session(&Session::default())?;
    store.clean_backups()?;
    drop((store, _mark));
    assert!(may_be_in_use_at(&base.0) && !separate_running_at(&base.0));
    Ok(())
}

pub struct Store {
    _lock: File,
    folder: PrivateFolder,
    settings: Option<Vec<u8>>,
    settings_missing: bool,
    generation: Option<u64>,
    /// The last record whose publication got no usable answer.
    attempt: Option<(u64, Session)>,
    unsure: bool,
    lost: Cell<bool>,
    since: RefCell<backup::Since>,
}

#[derive(Default)]
pub struct Loaded {
    pub session: Session,
    pub settings: Settings,
    pub warning: String,
    /// Set-aside records that someone should look at.
    pub notice: String,
}

// An I/O failure is not evidence of corruption. Only a file we have
// actually read and checked may be set aside as a bad generation.
struct Slot {
    file: File,
    decoded: io::Result<(u64, Session)>,
}

impl Store {
    pub fn acquire() -> io::Result<Self> {
        Self::at(local_app_data()?)
    }

    /// A background move notification must not create a profile.
    pub fn existing() -> io::Result<Self> {
        Self::lease(local_app_data()?, false)
    }

    /// The base is a known folder or a pre-existing, isolated test folder.
    pub fn at(base: PathBuf) -> io::Result<Self> {
        Self::lease(base, true)
    }

    fn lease(base: PathBuf, create: bool) -> io::Result<Self> {
        let base = local_base(&base)?;
        let folder = PrivateFolder::open(&base, FOLDER, create)?;
        let lock = options()
            .read(true)
            .write(true)
            .create(create)
            .truncate(false)
            .share_mode(FILE_SHARE_NONE.0)
            .open(folder.path.join(LOCK))
            .map_err(|e| {
                if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) {
                    io::Error::new(io::ErrorKind::WouldBlock, "另一個視窗正在管理工作階段")
                } else {
                    e
                }
            })?;
        check_file(&lock, &folder.expected.join(LOCK))?;
        Ok(Self {
            _lock: lock,
            folder,
            settings: None,
            settings_missing: false,
            generation: None,
            attempt: None,
            unsure: false,
            lost: Cell::new(false),
            since: Default::default(),
        })
    }

    /// Defaults should only be saved automatically on a confirmed absence.
    pub fn needs_settings(&self) -> bool {
        self.settings_missing
    }

    pub fn load(&mut self) -> Loaded {
        let mut out = Loaded::default();
        let mut warnings = Vec::new();
        self.settings = None;
        self.settings_missing = false;
        match self.preferences() {
            Ok(Some((_, bytes, settings))) => {
                self.settings = Some(bytes);
                out.settings = settings;
            }
            Ok(None) => self.settings_missing = true,
            Err(e) => warnings.push(format!("{e}。已使用預設值，請檢查 {SETTINGS}，原檔已保留。")),
        }
        self.generation = None;
        self.attempt = None;
        for name in SLOTS {
            match self.slot(name, false).and_then(|slot| slot.map(|s| s.decoded).transpose()) {
                Ok(Some((n, session))) if Some(n) >= self.generation => {
                    self.generation = Some(n);
                    out.session = session;
                }
                Ok(_) => {}
                Err(e) => warnings.push(format!("無法還原 {name}（{e}），已保留原檔。")),
            }
        }
        out.warning = warnings.join(" ");
        // Reading them waits for a cleanup, so the start does not. All of them
        // were there before this run made anything.
        match self.set_aside() {
            Ok(bad) if !bad.is_empty() => {
                out.notice =
                    format!("有 {} 份待檢查的舊工作階段（*.bad），位置：{}", bad.len(), self.folder.path.display());
                let mut since = self.since.borrow_mut();
                bad.into_iter().for_each(|name| since.saw(name));
            }
            Ok(_) => {}
            Err(e) => out.notice = e.to_string(),
        }
        out
    }

    #[cfg(any(test, feature = "bench"))]
    pub fn write_session(&mut self, s: &Session) -> io::Result<()> {
        self.write_checked(s, &std::collections::HashSet::new())
    }

    pub fn write_checked(&mut self, s: &Session, unverified: &std::collections::HashSet<backup::Id>) -> io::Result<()> {
        // Re-check both generations and keep the best one open throughout
        // publication. Timestamps cannot establish which write came last.
        self.unsure = false;
        let mut slots = [self.slot(SLOTS[0], true)?, self.slot(SLOTS[1], true)?];
        let latest = slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                let (n, saved) = slot.as_ref()?.decoded.as_ref().ok()?;
                Some((*n, i, saved))
            })
            .max_by_key(|&(n, _, _)| n);
        if latest.map(|(n, _, _)| n) > self.generation {
            // Our own write may have landed although its reply was lost.
            // Only exactly the next generation with exactly that content.
            let next = self.generation.unwrap_or(0).checked_add(1);
            match (latest, &self.attempt) {
                (Some((n, _, saved)), Some((sent, record))) if Some(n) == next && n == *sent && saved == record => {
                    self.generation = Some(n);
                }
                _ => return Err(io::Error::other("工作階段已變動，請重新載入")),
            }
        }
        // A retry after a separate preferences failure must not rotate out
        // the preceding generation in favour of a duplicate.
        if latest.is_some_and(|(_, _, saved)| saved == s) && slots.iter().flatten().all(|slot| slot.decoded.is_ok()) {
            return Ok(());
        }
        let (n, target) = latest.map_or((0, 0), |(n, i, _)| (n, 1 - i));
        let next = n.checked_add(1).ok_or_else(|| io::Error::other("工作階段版本號已達上限"))?;
        let bytes = s.encode_generation(next)?;
        check_paths(s)?;
        let sent = self.publish(
            SLOTS[target],
            |f| f.write_all(&bytes),
            || {
                // A sound session can still point to a damaged dormant
                // draft. Preserve its predecessor before losing the last
                // reference, using the same handles that chose the target.
                let archive = match (&slots[1 - target], &slots[target]) {
                    (Some(Slot { decoded: Ok((_, current)), .. }), Some(Slot { decoded: Ok((_, old)), .. })) => {
                        self.needs_fallback(old, current, s, unverified)
                    }
                    _ => false,
                };
                // Never replace a prior diagnostic or follow a swapped path.
                for (i, slot) in slots.iter().enumerate() {
                    let Some(slot) = slot else { continue };
                    if slot.decoded.is_err() || (i == target && archive) {
                        let name = format!("{}.{}.bad", SLOTS[i], unique());
                        rename(&slot.file, &self.folder.path.join(&name), false)?;
                        if slot.decoded.is_err() {
                            self.since.borrow_mut().saw(name.into());
                        }
                    }
                }
                Ok(slots[target].take().is_some_and(|s| s.decoded.is_ok() && !archive))
            },
        );
        self.unsure = sent.is_err() && self.lost.get();
        self.attempt = self.unsure.then(|| (next, s.clone()));
        sent?;
        self.generation = Some(next);
        Ok(())
    }

    /// Whether the record of the last `write_checked` that failed may
    /// have been published all the same. Its files must then stay.
    pub fn unsure(&self) -> bool {
        self.unsure
    }

    /// Once the new generation is safe, honour a clear request in the
    /// fallback too. Do not change its tabs, drafts or generation number.
    pub fn forget_old_recent(&self) -> io::Result<()> {
        self.edit_fallback(|s, _| {
            let changed = !s.recent.is_empty();
            s.recent.clear();
            changed
        })
    }

    /// Disabling backup requires a confirmed session without draft
    /// references first. Keep the previous generation usable for files.
    pub fn forget_old_drafts(&self) -> io::Result<()> {
        self.edit_fallback(|s, current| {
            if s.tabs.iter().all(|t| t.backup.is_none()) {
                return false;
            }
            // The draft may have been converted without saving. Only the
            // same saved version can supply an explicit encoding. Otherwise
            // let the normal reader detect it from the original bytes.
            let saved: std::collections::HashMap<_, _> = current
                .tabs
                .iter()
                .filter(|t| t.backup.is_none() && t.stamp.is_some() && t.digest.is_some())
                .filter_map(|t| Some((t.path.as_deref()?, t)))
                .collect();
            let active = s.tabs[s.active].path.clone();
            s.tabs.retain(|t| t.path.is_some());
            s.active = s.tabs.iter().position(|t| t.path == active).unwrap_or(0);
            for t in &mut s.tabs {
                if t.backup.take().is_some() {
                    t.previous_backup = None;
                    t.enc = t
                        .path
                        .as_deref()
                        .and_then(|name| saved.get(name))
                        .filter(|file| file.stamp == t.stamp && file.digest == t.digest)
                        .and_then(|file| file.enc);
                    let len = t.stamp.map_or(0, |f| f.len);
                    t.top = t.top.min(len);
                    t.caret = t.caret.min(len);
                    t.anchor = t.anchor.min(len);
                }
            }
            true
        })
    }

    fn edit_fallback(&self, change: impl FnOnce(&mut Session, &Session) -> bool) -> io::Result<()> {
        // Keep the confirmed generation open until the older slot is safe.
        let changed = || io::Error::other("工作階段已變動，請重新載入");
        let mut current = None;
        let mut previous = None;
        for name in SLOTS {
            let Some(slot) = self.slot(name, true)? else { continue };
            let (generation, session) = slot.decoded?;
            if Some(generation) == self.generation && current.is_none() {
                current = Some((slot.file, session));
            } else if Some(generation) < self.generation && previous.is_none() {
                previous = Some((name, slot.file, generation, session));
            } else {
                return Err(changed());
            }
        }
        let (_held, latest) = current.ok_or_else(changed)?;
        let Some((name, file, generation, mut session)) = previous else { return Ok(()) };
        if !change(&mut session, &latest) {
            return Ok(());
        }
        let bytes = session.encode_generation(generation)?;
        self.publish(
            name,
            |f| f.write_all(&bytes),
            move || {
                drop(file);
                Ok(true)
            },
        )
    }

    pub fn write_settings(&mut self, s: &Settings) -> io::Result<()> {
        let bytes = s.encode();
        Settings::decode(&bytes)?;
        let old = self.preferences()?;
        if old.as_ref().map(|(_, b, _)| b) != self.settings.as_ref() {
            return Err(io::Error::other("設定檔已變動，請重新載入。原檔已保留"));
        }
        self.publish(
            SETTINGS,
            |f| f.write_all(&bytes),
            move || {
                let replace = old.is_some();
                drop(old);
                Ok(replace)
            },
        )?;
        self.settings = Some(bytes);
        self.settings_missing = false;
        Ok(())
    }

    /// The names of the records set aside as `.bad`, without opening them.
    fn set_aside(&self) -> io::Result<Vec<OsString>> {
        let mut found = Vec::new();
        for (n, entry) in fs::read_dir(&self.folder.path)?.enumerate() {
            if n >= 4096 {
                return Err(io::Error::other("工作階段資料夾的檔案過多，已暫停清理備份"));
            }
            let name = entry?.file_name();
            if Path::new(&name).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bad")) {
                found.push(name);
            }
        }
        Ok(found)
    }

    /// Those records, with what can still be read of each. One that cannot
    /// be read has references nobody knows.
    pub(super) fn archived(&self) -> io::Result<Vec<(OsString, Option<Session>)>> {
        let mut found = Vec::new();
        for name in self.set_aside()? {
            let Some(text) = name.to_str() else {
                self.since.borrow_mut().saw(name.clone());
                found.push((name, None));
                continue;
            };
            let read = self.open(text, false).and_then(|file| {
                let Some(file) = file else { return Ok(None) };
                let bytes = read_bounded(&file, session::MAX_BYTES)?;
                Session::decode_generation(&bytes).map(|(_, s)| Some(s))
            });
            if read.is_err() {
                self.since.borrow_mut().saw(name.clone());
            }
            found.push((name, read.ok().flatten()));
        }
        Ok(found)
    }

    /// Cleanup needs every reference, including the previous generation.
    /// No published record means no basis for discarding backup files.
    pub fn generations(&self) -> io::Result<Vec<Session>> {
        let mut sessions = Vec::new();
        let mut latest = None;
        for name in SLOTS {
            if let Some(slot) = self.slot(name, false)? {
                let (n, saved) = slot.decoded?;
                latest = latest.max(Some(n));
                sessions.push(saved);
            }
        }
        if latest.is_none() || latest != self.generation {
            return Err(io::Error::other("無法核對目前工作階段，已暫停清理備份"));
        }
        Ok(sessions)
    }

    fn slot(&self, name: &str, updating: bool) -> io::Result<Option<Slot>> {
        let Some(file) = self.open(name, updating)? else { return Ok(None) };
        let bytes = read_bounded(&file, session::MAX_BYTES)?;
        let decoded = Session::decode_generation(&bytes).and_then(|(n, value)| {
            check_paths(&value)?;
            Ok((n, value))
        });
        Ok(Some(Slot { file, decoded }))
    }

    fn preferences(&self) -> io::Result<Option<(File, Vec<u8>, Settings)>> {
        let Some(file) = self.open(SETTINGS, false)? else { return Ok(None) };
        let bytes = read_bounded(&file, settings::MAX_BYTES)?;
        let settings = Settings::decode(&bytes)?;
        Ok(Some((file, bytes, settings)))
    }

    fn open(&self, name: &str, updating: bool) -> io::Result<Option<File>> {
        let access = if updating { FILE_GENERIC_READ | DELETE } else { FILE_GENERIC_READ };
        let opened = options().access_mode(access.0).share_mode(FILE_SHARE_READ.0).open(self.folder.path.join(name));
        let file = match opened {
            Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => return Ok(None),
            result => regular(result?)?,
        };
        check_file(&file, &self.folder.expected.join(name))?;
        Ok(Some(file))
    }

    fn publish(
        &self,
        name: &str,
        write: impl FnOnce(&mut File) -> io::Result<()>,
        prepare: impl FnOnce() -> io::Result<bool>,
    ) -> io::Result<()> {
        self.lost.set(false);
        let tmp = format!("{}.tmp", unique());
        let mut opts = options();
        opts.access_mode((FILE_GENERIC_WRITE | FILE_GENERIC_READ | DELETE).0)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_NONE.0);
        let mut pending = PendingFile::created(super::create(&mut opts, &self.folder.path.join(&tmp), false)?);
        let staged = check_file(&pending.file, &self.folder.expected.join(&tmp))?;
        delete(&pending.file)?;
        write(&mut pending.file)?;
        pending.sync()?;
        // Only a complete, flushed file may survive the gap before its rename.
        spare(&pending.file)?;
        let replace = prepare()?;
        let renamed = pending.rename(&staged, &self.folder.path.join(name), replace);
        #[cfg(test)]
        let renamed =
            renamed.and_then(|()| crate::files::interruption::at(crate::files::interruption::Point::Published));
        // Cleanup stays off only if the file may have moved.
        self.lost.set(renamed.is_err() && !pending.cleanup);
        renamed
    }
}

fn check_paths(s: &Session) -> io::Result<()> {
    for path in s.tabs.iter().filter_map(|entry| entry.path.as_ref()).chain(&s.recent) {
        disk_path(Path::new(path))?;
    }
    Ok(())
}

// One extra byte lets the decoder report oversize input without allocating
// for the rest of the file, including a line number for bad preferences.
fn read_bounded(mut file: &File, max: usize) -> io::Result<Vec<u8>> {
    let n = file.metadata()?.len().min((max + 1) as u64);
    let mut bytes = vec![0; n as usize];
    file.read_exact(&mut bytes)?;
    Ok(bytes)
}

fn options() -> OpenOptions {
    let mut o = OpenOptions::new();
    o.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).security_qos_flags(1 << 16);
    o
}

const LOG_LIMIT: u64 = 64 << 10;

#[cfg(test)]
pub(crate) static TEST_LOG_BASE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

fn log_base() -> io::Result<PathBuf> {
    #[cfg(test)]
    return TEST_LOG_BASE.get().cloned().ok_or(io::ErrorKind::NotFound.into());
    #[cfg(not(test))]
    local_app_data()
}

/// Two append-only segments per UTC day and category. A busy, damaged or
/// foreign file is left alone. Never rotate by deleting another file.
pub(crate) fn diagnostic(record: &crate::diagnostics::Record) -> io::Result<()> {
    diagnostic_at(&log_base()?, record)
}

fn diagnostic_at(base: &Path, record: &crate::diagnostics::Record) -> io::Result<()> {
    let folder = PrivateFolder::open(&local_base(base)?, "Logs", true)?;
    let name = record.name();
    let line = record.line();
    let segment = |name: &str| -> io::Result<File> {
        let path = folder.path.join(name);
        // FILE_APPEND_DATA only. No truncation, even if another window races
        // us or a name has been replaced since the previous report.
        let mut o = options();
        o.read(true).append(true).share_mode(FILE_SHARE_NONE.0);
        let (mut f, fresh) = match o.create_new(true).open(&path) {
            Ok(f) => (f, true),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (o.create_new(false).open(&path)?, false),
            Err(e) => return Err(e),
        };
        check_file(&f, &folder.expected.join(name))?;
        let meta = f.metadata()?;
        let tag = format!("FastEdit log v1 {name} {:016X}\n", meta.creation_time());
        if meta.len() > LOG_LIMIT.saturating_sub(line.len() as u64) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        if fresh {
            f.write_all(tag.as_bytes())?;
        } else {
            let mut head = vec![0; tag.len()];
            f.read_exact(&mut head)?;
            if head != tag.as_bytes() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            // Do not splice an event onto an interrupted last line.
            use std::io::{Seek, SeekFrom};
            f.seek(SeekFrom::End(-1))?;
            let mut tail = [0];
            f.read_exact(&mut tail)?;
            if tail[0] != b'\n' {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        Ok(f)
    };
    // Try a second segment only before writing the actual event. A sync
    // failure leaves the fate of the first write unknown.
    let mut f = segment(&name).or_else(|_| segment(&format!("more-{name}")))?;
    f.write_all(line.as_bytes())?;
    f.sync_data()
}

/// Only record the program's location, never the document or panic payload.
/// Preserve the first report until it is removed. A name is not proof of ownership.
pub fn record_crash(at: &str) -> io::Result<()> {
    crash_at(&log_base()?, at)
}

fn crash_at(base: &Path, at: &str) -> io::Result<()> {
    let base = local_base(base)?;
    let name = "crash.txt";
    let expected = private_path(&base, name)?;
    let root = base.join("FastEdit");
    let _pin = pin(&root, expected.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let mut file = options()
        .access_mode((FILE_GENERIC_WRITE | FILE_GENERIC_READ | DELETE).0)
        .write(true)
        .create_new(true)
        .share_mode(FILE_SHARE_NONE.0)
        .open(root.join(name))?;
    let saved = check_file(&file, &expected)
        .and_then(|_| writeln!(file, "FastEdit {}\n{at}", env!("CARGO_PKG_VERSION")))
        .and_then(|()| file.sync_all());
    if saved.is_err() {
        let _ = delete(&file);
    }
    saved
}

fn local_base(base: &Path) -> io::Result<PathBuf> {
    let base = disk_path(base)?;
    local_drive(&base)?;
    let base = fs::canonicalize(base)?;
    local_drive(&base)?;
    Ok(base)
}

fn local_drive(path: &Path) -> io::Result<()> {
    if !super::fixed_drive(path) {
        return Err(io::Error::other("工作階段檔只能存放在本機固定磁碟"));
    }
    Ok(())
}

/// Keep both directories pinned before inspecting their contents. The
/// system may redirect the base, but neither application directory.
pub(super) struct PrivateFolder {
    _pins: [File; 2],
    pub(super) path: PathBuf,
    pub(super) expected: PathBuf,
}

impl PrivateFolder {
    pub(super) fn open(base: &Path, kind: &str, create: bool) -> io::Result<Self> {
        let expected = private_path(base, kind)?;
        let parent = base.join("FastEdit");
        let path = parent.join(kind);
        // Check the parent before creating anything underneath it.
        let hold = if create { pin } else { pin_existing };
        let pins = [hold(&parent, expected.parent().unwrap())?, hold(&path, &expected)?];
        Ok(Self { _pins: pins, path, expected })
    }
}

// Hold both private directories without delete sharing. Neither can be
// renamed out of the way between validating a handle and publishing it.
fn pin(path: &Path, expected: &Path) -> io::Result<File> {
    match fs::create_dir(path) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => {}
    }
    pin_existing(path, expected)
}

fn pin_existing(path: &Path, expected: &Path) -> io::Result<File> {
    let f = options()
        .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .open(path)?;
    let m = f.metadata()?;
    if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !same_path(&real_path(&f)?, expected) {
        return Err(io::Error::other("私用資料夾指向別的位置，請檢查資料夾連結"));
    }
    Ok(f)
}

pub(super) fn single_name(file: &File) -> io::Result<PathBuf> {
    let info = super::information(file)?;
    let forbidden = FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY;
    if info.nNumberOfLinks != 1 || info.dwFileAttributes & forbidden.0 != 0 {
        return Err(io::Error::other("檔案類型或連結異常，已停止讀寫"));
    }
    real_path(file)
}

// Return the exact spelling observed on this handle. The pinned folder
// may differ in case from the expected name, but cleanup after an error
// requires an exact match with the original observation.
fn check_file(file: &File, expected: &Path) -> io::Result<PathBuf> {
    let observed = single_name(file)?;
    if !same_path(&observed, expected) {
        return Err(io::Error::other("私用檔案的位置或連結異常，已停止讀寫"));
    }
    Ok(observed)
}

// Keep the source exclusively open until the single rename. The destination
// is an absolute name under the pinned directory, never supplied by a session.
pub(super) fn rename(file: &File, to: &Path, replace: bool) -> io::Result<()> {
    let name = wide(to);
    let bytes = std::mem::size_of_val(name.as_slice());
    let size = std::mem::size_of::<FILE_RENAME_INFO>() + bytes;
    let size32 = u32::try_from(size).map_err(|_| io::ErrorKind::InvalidInput)?;
    let mut buffer = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFO>();
    // SAFETY: pointer-aligned, zeroed storage for the header and trailing
    // UTF-16 name, including its NUL. Windows takes a byte count without NUL.
    // Both the file handle and the buffer outlive the synchronous call.
    unsafe {
        (*info).Anonymous.ReplaceIfExists = replace;
        (*info).FileNameLength = (bytes - 2) as u32;
        let dest = std::ptr::addr_of_mut!((*info).FileName).cast::<u16>();
        std::ptr::copy_nonoverlapping(name.as_ptr(), dest, name.len());
        SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileRenameInfo, info.cast(), size32).map_err(rename_error)?;
    }
    Ok(())
}

// The binding wraps GetLastError in an HRESULT. io::Error expects the
// original Win32 code for both ErrorKind and raw_os_error. Only unwrap
// exact Win32 results, never infer a retry from the low bits alone.
fn rename_error(error: windows::core::Error) -> io::Error {
    match WIN32_ERROR::from_error(&error).filter(|code| code.to_hresult() == error.code()) {
        Some(code) => io::Error::from_raw_os_error(code.0 as i32),
        None => error.into(),
    }
}

#[cfg(test)]
mod tests;
