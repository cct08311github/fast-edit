//! Immutable drafts and local copies under the session lease. The worker
//! serializes writing a draft, publishing a session and collecting orphans.
//! A new draft never overwrites a file needed by either generation.
use super::{check_file, delete, options, pin, pin_existing, regular, PendingFile, Store};
use crate::files::spare;
use crate::files::{index_threads, is_encrypted, Stamp};
use fastedit_core::backup::{self, Checksum};
use fastedit_core::filelist::path_key;
use fastedit_core::session::{Entry, Session};
use fastedit_core::{Enc, Snapshot, Source, SMALL_FILE};
use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::{
    ERROR_EFS_DISABLED, ERROR_NO_EFS, ERROR_SHARING_VIOLATION, ERROR_VOLUME_NOT_SUPPORT_EFS, HANDLE,
};
use windows::Win32::System::SystemServices::FILE_SUPPORTS_ENCRYPTION;
use windows::Win32::Storage::FileSystem::*;
use crate::files::new_id;

pub type Id = [u8; 16];

struct PendingCheck {
    cancel: Arc<AtomicBool>,
    receipt: Option<Saved>,
}

/// Reused drafts are verified only when discarding their predecessor.
/// A live receipt additionally identifies the exact expected contents.
#[derive(Default)]
pub(crate) struct Unverified(HashMap<Id, PendingCheck>);

impl Unverified {
    pub(crate) fn track(&mut self, id: Id, cancel: &Arc<AtomicBool>) {
        self.0.entry(id).or_insert_with(|| PendingCheck { cancel: cancel.clone(), receipt: None });
    }

    pub(crate) fn reuse(&mut self, saved: Saved, cancel: &Arc<AtomicBool>) {
        self.0.insert(saved.id, PendingCheck { cancel: cancel.clone(), receipt: Some(saved) });
    }
}

impl FromIterator<Id> for Unverified {
    fn from_iter<I: IntoIterator<Item = Id>>(ids: I) -> Self {
        Self(ids.into_iter().map(|id| (id, PendingCheck { cancel: Arc::default(), receipt: None })).collect())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Base {
    id: Id,
    len: u64,
    crc: u32,
    // Only observed on the live handle. Never trust identity or timestamps
    // from a session or draft as a substitute for checking the bytes on restore.
    stamp: Option<Stamp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Saved {
    pub id: Id,
    pub base: Option<Base>,
    // Actual draft protection. A copy can be encrypted independently
    // after the session was committed.
    pub encrypted: bool,
    // Bind a live receipt to the payload actually encoded or restored.
    // A different, internally valid payload is not the same draft.
    payload_crc: [u8; 4],
}

impl Saved {
    pub(crate) fn requires_encryption(self) -> bool {
        self.encrypted || self.base.and_then(|b| b.stamp).is_some_and(|s| s.encrypted)
    }
}

pub struct Recovered {
    pub saved: Saved,
    pub snap: Snapshot,
    pub source: Arc<Source>,
}

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Remaining {
    pub drafts: usize,
    pub copies: usize,
    pub parts: usize,
    pub folder: PathBuf,
}

const FOLDER: &str = "backups";
const SYNC: usize = 64 << 20;
// Bound the page counts allocated by build_index, even for sparse files.
const MAX_BASE: u64 = 1 << 40;
const HEADER: usize = 68;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "備份或本機副本不完整，已保留原檔")
}

fn observed_efs(meta: &fs::Metadata) -> bool {
    // The test volume may encrypt everything, even with the request omitted.
    #[cfg(test)]
    if crate::files::tests::IGNORE_ENCRYPTION.get() {
        return false;
    }
    is_encrypted(meta)
}

fn require_encryption(required: bool, actual: bool) -> io::Result<()> {
    if required && !actual {
        Err(io::Error::other("無法確認備份及本機副本已加密，已停止讀寫"))
    } else {
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Key {
    Draft(Id),
    Copy(Id),
}

/// Names used by this checkpoint, including files whose rename reply
/// may have been lost. They do not authorize restore or future reuse.
/// Only files observed at their final name belong to this checkpoint.
#[derive(Default)]
pub struct BatchFiles {
    reused: HashSet<Key>,
    attempted: HashSet<Key>,
    created: Vec<Key>,
    uncertain_draft: bool,
}

/// While a set-aside record cannot be read, only what this run created
/// after it appeared is known not to be referenced by it.
#[derive(Default)]
pub(super) struct Since {
    fresh: HashSet<Key>,
    unreadable: HashSet<OsString>,
}

impl Since {
    pub(super) fn saw(&mut self, name: OsString) {
        if self.unreadable.insert(name) {
            self.fresh.clear();
        }
    }
}

impl Key {
    fn id(self) -> Id {
        match self {
            Self::Draft(id) | Self::Copy(id) => id,
        }
    }

    fn magic(self) -> &'static [u8; 8] {
        match self {
            Self::Draft(_) => b"FEDIT-D\x01",
            Self::Copy(_) => b"FEDIT-B\x01",
        }
    }

    fn name(self) -> String {
        let ext = match self {
            Self::Draft(_) => "draft",
            Self::Copy(_) => "base",
        };
        format!("{:032x}.{ext}", u128::from_be_bytes(self.id()))
    }

    fn parse(name: &str) -> Option<Self> {
        let (hex, ext) = name.split_once('.')?;
        let id = u128::from_str_radix(hex, 16).ok()?.to_be_bytes();
        let key = match ext {
            "draft" => Self::Draft(id),
            "base" => Self::Copy(id),
            _ => return None,
        };
        (key.name() == name).then_some(key)
    }
}

fn checksum(bytes: &[u8]) -> u32 {
    let mut sum = Checksum::default();
    sum.update(bytes);
    sum.finish()
}

// Drafts start with this record. Copies end with it so original offsets
// remain valid and even a copy orphaned before publication identifies itself.
// The checksum detects damage, not malicious changes by the same user.
fn record(key: Key, base: Option<Base>, encrypted: bool, bytes: u64) -> [u8; HEADER] {
    let mut h = [0u8; HEADER];
    h[..8].copy_from_slice(key.magic());
    h[8..24].copy_from_slice(&key.id());
    if let Some(b) = base {
        h[24..40].copy_from_slice(&b.id);
        h[40..48].copy_from_slice(&b.len.to_le_bytes());
        h[48..52].copy_from_slice(&b.crc.to_le_bytes());
    }
    h[52] = u8::from(encrypted);
    h[56..64].copy_from_slice(&bytes.to_le_bytes());
    let crc = checksum(&h[..64]);
    h[64..].copy_from_slice(&crc.to_le_bytes());
    h
}

fn draft_size_is_valid(bytes: u64) -> bool {
    (4..=backup::MAX_BYTES).contains(&bytes)
}

fn payload_crc(file: &mut File) -> io::Result<[u8; 4]> {
    let mut crc = [0; 4];
    file.seek(SeekFrom::End(-4))?;
    file.read_exact(&mut crc)?;
    Ok(crc)
}

fn inspect(file: &mut File, key: Key, encrypted: bool) -> io::Result<(Saved, u64)> {
    let meta = file.metadata()?;
    let bytes = meta.len().checked_sub(HEADER as u64).ok_or_else(invalid)?;
    let mut h = [0; HEADER];
    if matches!(key, Key::Copy(_)) {
        file.seek(SeekFrom::Start(bytes))?;
    }
    file.read_exact(&mut h)?;
    let id = key.id();
    let base = (h[24..40] != [0; 16]).then(|| Base {
        id: h[24..40].try_into().unwrap(),
        len: u64::from_le_bytes(h[40..48].try_into().unwrap()),
        crc: u32::from_le_bytes(h[48..52].try_into().unwrap()),
        stamp: None,
    });
    // Re-encoding checks the version, both identities, lengths, reserved
    // fields, flag values and CRC without accepting noncanonical records.
    let shape = match key {
        Key::Draft(_) => draft_size_is_valid(bytes) && !base.is_some_and(|b| b.id == id),
        Key::Copy(_) => base.is_some_and(|b| b.id == id && b.len == bytes),
    };
    if !shape || base.is_some_and(|b| b.len > MAX_BASE) || h != record(key, base, h[52] == 1, bytes) {
        return Err(invalid());
    }
    let actual = observed_efs(&meta);
    require_encryption(encrypted || h[52] == 1, actual)?;
    Ok((Saved { id, base, encrypted: actual, payload_crc: [0; 4] }, bytes))
}

// A codec may write a very large piece in one call. Keep the maximum dirty
// interval independent of both the piece boundaries and short disk writes.
struct Synced<'a> {
    file: &'a mut File,
    pending: usize,
    cancel: &'a AtomicBool,
}

impl Write for Synced<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // write_all retries Interrupted. Return a terminal error to the
        // codec and translate it once, at the checkpoint boundary.
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("已取消寫入備份"));
        }
        // Flush before accepting the next chunk. An interrupted flush
        // may be retried by write_all without repeating a completed write.
        if self.pending == SYNC {
            self.file.sync_data()?;
            self.pending = 0;
        }
        let n = self.file.write(&buf[..buf.len().min(SYNC - self.pending).min(1 << 20)])?;
        self.pending += n;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

fn check_cancel(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

struct Payload<'a> {
    file: File,
    cancel: &'a AtomicBool,
}

impl Read for Payload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        // read_exact retries Interrupted. Stop the codec first, then map
        // cancellation back to Interrupted at the public boundary.
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::other("已取消還原備份"));
        }
        self.file.read(buf)
    }
}

fn scan(source: &Source, cancel: &AtomicBool, mut consume: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<u32> {
    let mut sum = Checksum::default();
    source.scan_blocks(cancel, |part| {
        consume(part)?;
        sum.update(part);
        #[cfg(test)]
        if tests::CANCEL_SCAN.replace(false) {
            cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    })?;
    Ok(sum.finish())
}

struct Backups {
    folder: File,
    path: PathBuf,
    expected: PathBuf,
}

fn check_count(index: usize) -> io::Result<()> {
    if index >= 32_768 {
        return Err(io::Error::other("備份資料夾的檔案過多，無法一次核對全部檔案"));
    }
    Ok(())
}

impl Backups {
    fn at(store: &Store, create: bool) -> io::Result<Self> {
        let path = store.folder.path.join(FOLDER);
        let expected = store.folder.expected.join(FOLDER);
        let hold = if create { pin } else { pin_existing };
        Ok(Self { folder: hold(&path, &expected)?, path, expected })
    }

    fn open(&self, name: &str, exclusive: bool) -> io::Result<File> {
        let (access, share) =
            if exclusive { (FILE_GENERIC_READ | DELETE, FILE_SHARE_NONE) } else { (FILE_GENERIC_READ, FILE_SHARE_READ) };
        let f = regular(options().access_mode(access.0).share_mode(share.0).open(self.path.join(name))?)?;
        check_file(&f, &self.expected.join(name))?;
        if f.metadata()?.file_attributes() & FILE_ATTRIBUTE_DEVICE.0 != 0 {
            return Err(invalid());
        }
        Ok(f)
    }

    #[cfg(test)]
    fn publish<T>(&self, key: Key, encrypted: bool, write: impl FnOnce(&mut File, bool) -> io::Result<T>) -> io::Result<T> {
        self.publish_tracked(key, encrypted, &mut BatchFiles::default(), &AtomicBool::new(false), write)
    }

    fn publish_tracked<T>(
        &self, key: Key, encrypted: bool, batch: &mut BatchFiles, cancel: &AtomicBool,
        write: impl FnOnce(&mut File, bool) -> io::Result<T>,
    ) -> io::Result<T> {
        check_cancel(cancel)?;
        batch.attempted.insert(key);
        let name = key.name();
        let tmp = format!("{name}.part");
        let mut o = options();
        o.access_mode((FILE_GENERIC_WRITE | FILE_GENERIC_READ | DELETE).0)
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_NONE.0);
        #[cfg(test)]
        if encrypted {
            crate::files::interruption::at(crate::files::interruption::Point::Encrypt)?;
        }
        #[cfg(test)]
        let ask = encrypted && !crate::files::tests::IGNORE_ENCRYPTION.get();
        #[cfg(not(test))]
        let ask = encrypted;
        if ask {
            o.attributes(FILE_ATTRIBUTE_ENCRYPTED.0);
        }
        let mut pending = PendingFile::created(regular(o.open(self.path.join(&tmp))?)?);
        let f = &mut pending.file;
        let staged = check_file(f, &self.expected.join(&tmp))?;
        delete(&pending.file)?;
        let f = &mut pending.file;
        let actual = observed_efs(&f.metadata()?);
        require_encryption(encrypted, actual)?;
        let result = write(f, actual);
        check_cancel(cancel)?;
        let result = result?;
        pending.sync()?;
        check_cancel(cancel)?;
        // Only a complete, flushed file may survive the gap before its rename.
        spare(&pending.file)?;
        let f = &pending.file;
        check_file(f, &staged)?;
        require_encryption(actual, observed_efs(&f.metadata()?))?;
        let sent = pending.rename(&staged, &self.path.join(&name), false);
        // A collision never grants ownership of the destination. After a
        // lost response, ask the original handle where its only name is.
        let confirmed = || {
            #[cfg(test)]
            if tests::NAME_UNAVAILABLE.replace(false) {
                return false;
            }
            super::single_name(&pending.file)
                .is_ok_and(|now| now.as_os_str() == staged.with_file_name(&name).as_os_str())
        };
        if sent.is_ok() || confirmed() {
            batch.created.push(key);
        } else if !pending.cleanup && matches!(key, Key::Draft(_)) {
            batch.uncertain_draft = true;
        }
        sent?;
        Ok(result)
    }

    fn open_base(&self, base: Base, encrypted: bool) -> io::Result<(Base, File)> {
        let key = Key::Copy(base.id);
        let mut file = self.open(&key.name(), false)?;
        let (footer, _) = inspect(&mut file, key, encrypted)?;
        if footer.base != Some(Base { stamp: None, ..base }) {
            return Err(invalid());
        }
        let stamp = Stamp::of(&file)?;
        if base.stamp.is_some_and(|old| old != stamp || old.id.1 == 0) {
            return Err(invalid());
        }
        Ok((Base { stamp: Some(stamp), ..base }, file))
    }

    fn pin_base(&self, saved: &mut Saved) -> io::Result<Option<(Base, File)>> {
        let Some(b) = saved.base else { return Ok(None) };
        let (base, file) = self.open_base(b, saved.encrypted)?;
        saved.base = Some(base);
        Ok(Some((base, file)))
    }

    fn checked_base(
        &self,
        saved: &mut Saved,
        cancel: &AtomicBool,
        on_page: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Option<Arc<Source>>> {
        Self::check_copy(self.pin_base(saved)?, cancel, on_page)
    }

    fn check_copy(
        copy: Option<(Base, File)>,
        cancel: &AtomicBool,
        on_page: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Option<Arc<Source>>> {
        let Some((base, file)) = copy else { return Ok(None) };
        // Use only the validated handle. A local copy must not use the
        // shared-file reconnect path after a read error.
        let src = Source::from_pinned(Path::new(""), file, base.len, on_page);
        if scan(&src, cancel, |_| Ok(()))? != base.crc {
            return Err(invalid());
        }
        Ok(Some(src))
    }

    #[cfg(test)]
    fn save_base(&self, src: &Source, encrypted: bool, reuse: Option<Base>, batch: &mut BatchFiles) -> io::Result<(Base, File)> {
        self.save_base_while(src, encrypted, reuse, batch, &AtomicBool::new(false))
    }

    fn save_base_while(
        &self, src: &Source, encrypted: bool, reuse: Option<Base>, batch: &mut BatchFiles, cancel: &AtomicBool,
    ) -> io::Result<(Base, File)> {
        check_cancel(cancel)?;
        let len = src.len();
        if len > MAX_BASE {
            return Err(io::Error::other("本機副本超過 1 TiB，無法備份"));
        }
        // The worker binds reuse to the same immutable source. An absent,
        // changed or insufficiently protected copy must be rebuilt.
        if let Some(b) = reuse.filter(|b| b.len == len && b.stamp.is_some()) {
            if let Ok(opened) = self.open_base(b, encrypted) {
                batch.reused.insert(Key::Copy(b.id));
                return Ok(opened);
            }
        }
        let id = new_id()?;
        let key = Key::Copy(id);
        let base = self.publish_tracked(key, encrypted, batch, cancel, |file, actual| {
            file.set_len(len + HEADER as u64)?;
            let mut out = Synced { file, pending: 0, cancel };
            let crc = scan(src, cancel, |b| out.write_all(b))?;
            let base = Base { id, len, crc, stamp: None };
            out.write_all(&record(key, Some(base), actual, len))?;
            Ok(base)
        })?;
        self.open_base(base, encrypted)
    }

    fn draft(&self, id: Id, encrypted: bool) -> io::Result<(Saved, File, u64)> {
        let key = Key::Draft(id);
        let mut f = self.open(&key.name(), false)?;
        let (mut saved, bytes) = inspect(&mut f, key, encrypted)?;
        saved.payload_crc = payload_crc(&mut f)?;
        f.seek(SeekFrom::Start(HEADER as u64))?;
        Ok((saved, f, bytes))
    }

    // Never remove through a name alone. An incomplete, exclusively
    // held part cannot have been published. Keep it for inspection, but
    // it does not pin unrelated copies. A damaged final draft does.
    fn retire(&self, key: Key, name: &str, fresh: &mut HashSet<Key>) -> io::Result<bool> {
        let mut file = match self.open(name, true) {
            Ok(file) => file,
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.0 as i32) => return Ok(false),
            Err(e) => return Err(e),
        };
        let part = name.ends_with(".part");
        if inspect(&mut file, key, false).is_err() {
            return Ok(part);
        }
        delete(&file)?;
        if !part {
            // Removing a sibling part says nothing about the final file.
            fresh.remove(&key);
        }
        Ok(true)
    }

    fn collect(&self, keep: &HashSet<Key>, known: bool, fresh: &mut HashSet<Key>, copies_safe: bool) -> io::Result<()> {
        let names = fs::read_dir(&self.path)?.map(|e| e.map(|e| e.file_name()));
        self.collect_names(names, keep, known, fresh, copies_safe)
    }

    fn collect_names(
        &self, names: impl Iterator<Item = io::Result<OsString>>, keep: &HashSet<Key>, known: bool,
        fresh: &mut HashSet<Key>, mut copies_safe: bool,
    ) -> io::Result<()> {
        let mut first = None;
        let mut drafts: Vec<(Key, String)> = Vec::new();
        let mut copies = Vec::new();
        for entry in names {
            let name = match entry {
                Ok(n) => n,
                Err(e) => {
                    first.get_or_insert(e);
                    copies_safe = false;
                    continue;
                }
            };
            let Some(name) = name.into_string().ok() else { continue };
            let Some(key) = Key::parse(name.strip_suffix(".part").unwrap_or(&name)) else { continue };
            if keep.contains(&key) || (!known && !fresh.contains(&key)) {
                continue;
            }
            // Keep the queue bounded. Once we must modify the directory
            // during enumeration, a complete list can no longer be proven.
            // Continue retiring verified drafts, but defer every copy.
            if let Err(e) = check_count(drafts.len() + copies.len()) {
                first.get_or_insert(e);
                copies_safe = false;
                copies.clear();
                for (key, name) in drafts.drain(..) {
                    let _ = self.retire(key, &name, fresh);
                }
            }
            match key {
                Key::Draft(_) => drafts.push((key, name)),
                Key::Copy(_) if copies_safe => copies.push((key, name)),
                _ => {}
            }
        }
        for (key, name) in drafts {
            match self.retire(key, &name, fresh) {
                Ok(safe) => copies_safe &= safe,
                Err(e) => {
                    first.get_or_insert(e);
                    copies_safe = false;
                }
            }
        }
        if copies_safe {
            for (key, name) in copies {
                if let Err(e) = self.retire(key, &name, fresh) {
                    first.get_or_insert(e);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// All names and headers have been checked. Reading the actual bytes
/// needs neither a pathname nor the store mutex, even after rotation.
pub(crate) struct PinnedBackup {
    saved: Saved,
    file: File,
    bytes: u64,
    copy: Option<(Base, File)>,
    _folder: File,
}

impl PinnedBackup {
    pub(crate) fn read(self, enc: Enc, cancel: &AtomicBool, on_page: Arc<dyn Fn() + Send + Sync>) -> io::Result<Recovered> {
        check_cancel(cancel)?;
        let Self { saved, file, bytes, copy, .. } = self;
        let source = Backups::check_copy(copy, cancel, on_page)?;
        if let Some(src) = &source {
            if !src.build_index(enc, index_threads(), cancel, &|_| {}) {
                check_cancel(cancel)?;
                return Err(invalid());
            }
        }
        check_cancel(cancel)?;
        let decoded = backup::read(BufReader::new(Payload { file, cancel }), bytes, source);
        check_cancel(cancel)?;
        let (snap, source) = decoded?;
        if snap.enc != enc || (snap.len() > SMALL_FILE) != saved.base.is_some() {
            return Err(invalid());
        }
        Ok(Recovered { saved, snap, source })
    }
}

impl Store {
    #[cfg(test)]
    pub fn write_backup(&self, snap: &Snapshot, source: &Source, encrypted: bool, reuse: Option<Base>) -> io::Result<Saved> {
        self.stage_backup(snap, source, encrypted, reuse, &mut BatchFiles::default())
    }

    #[cfg(test)]
    pub fn stage_backup(
        &self, snap: &Snapshot, source: &Source, encrypted: bool, reuse: Option<Base>, batch: &mut BatchFiles,
    ) -> io::Result<Saved> {
        self.stage_backup_while(snap, source, encrypted, reuse, batch, &AtomicBool::new(false))
    }

    pub fn stage_backup_while(
        &self, snap: &Snapshot, source: &Source, encrypted: bool, reuse: Option<Base>, batch: &mut BatchFiles,
        cancel: &AtomicBool,
    ) -> io::Result<Saved> {
        check_cancel(cancel)?;
        let dir = Backups::at(self, true)?;
        let start = batch.created.len();
        let result = Self::stage_in(&dir, snap, source, encrypted, reuse, batch, cancel);
        // A base can have reached its final name even when no draft was
        // prepared. Do not re-register names from older attempts.
        self.since.borrow_mut().fresh.extend(&batch.created[start..]);
        result
    }

    fn stage_in(
        dir: &Backups, snap: &Snapshot, source: &Source, encrypted: bool, reuse: Option<Base>, batch: &mut BatchFiles,
        cancel: &AtomicBool,
    ) -> io::Result<Saved> {
        let encrypted =
            encrypted || reuse.and_then(|b| b.stamp).is_some_and(|s| s.encrypted) || observed_efs(&dir.folder.metadata()?);
        let large = snap.len() > SMALL_FILE;
        // Keep the base open without write/delete sharing through publication.
        let copy = large.then(|| dir.save_base_while(source, encrypted, reuse, batch, cancel)).transpose()?;
        let base = copy.as_ref().map(|(b, _)| *b);
        let encrypted = encrypted || base.and_then(|b| b.stamp).is_some_and(|s| s.encrypted);
        let id = new_id()?;
        let key = Key::Draft(id);
        dir.publish_tracked(key, encrypted, batch, cancel, |file, actual| {
            // Directory encryption may have changed since the copy opened.
            if let Some(b) = base {
                require_encryption(actual, b.stamp.is_some_and(|s| s.encrypted))?;
            }
            file.seek(SeekFrom::Start(HEADER as u64))?;
            {
                let mut out = BufWriter::with_capacity(64 << 10, Synced { file, pending: 0, cancel });
                backup::write(&mut out, snap, large.then_some(source))?;
                out.flush()?;
            }
            let bytes = file.stream_position()?.checked_sub(HEADER as u64).ok_or_else(invalid)?;
            if !draft_size_is_valid(bytes) {
                return Err(invalid());
            }
            file.rewind()?;
            file.write_all(&record(key, base, actual, bytes))?;
            Ok(Saved { id, base, encrypted: actual, payload_crc: payload_crc(file)? })
        })
    }

    /// Pin both objects while the checkpoint writer is excluded. These
    /// read handles deny write/delete sharing, including to our collector.
    pub(crate) fn pin_backup(&self, id: Id, encrypted: bool, cancel: &AtomicBool) -> io::Result<PinnedBackup> {
        check_cancel(cancel)?;
        let dir = Backups::at(self, false)?;
        let (mut saved, file, bytes) = dir.draft(id, encrypted)?;
        let copy = dir.pin_base(&mut saved)?;
        Ok(PinnedBackup { saved, file, bytes, copy, _folder: dir.folder })
    }

    #[cfg(test)]
    pub fn read_backup(
        &self,
        id: Id,
        enc: Enc,
        encrypted: bool,
        cancel: &AtomicBool,
        on_page: Arc<dyn Fn() + Send + Sync>,
    ) -> io::Result<Recovered> {
        self.pin_backup(id, encrypted, cancel)?.read(enc, cancel, on_page)
    }

    // Check the on-disk bytes and encoding without opening the original,
    // materializing the document or counting lines in the base again.
    fn verify_draft(&self, id: Id, enc: Enc, encrypted: bool, cancel: &AtomicBool) -> io::Result<Saved> {
        check_cancel(cancel)?;
        let dir = Backups::at(self, false)?;
        let (mut saved, file, bytes) = dir.draft(id, encrypted)?;
        #[cfg(test)]
        if tests::STOP_CHECK.get() {
            std::process::exit(77);
        }
        let mut payload = Payload { file, cancel };
        let verified = backup::verify(BufReader::new(&mut payload), bytes, saved.base.map(|b| b.len), enc);
        check_cancel(cancel)?;
        let len = verified?;
        if (len > SMALL_FILE) != saved.base.is_some() {
            return Err(invalid());
        }
        dir.checked_base(&mut saved, cancel, Arc::new(|| {}))?;
        Ok(saved)
    }

    #[cfg(test)]
    pub fn check_backup(&self, saved: Saved, enc: Enc, encrypted: bool) -> io::Result<()> {
        self.check_backup_while(saved, enc, encrypted, &AtomicBool::new(false))
    }

    pub fn check_backup_while(&self, saved: Saved, enc: Enc, encrypted: bool, cancel: &AtomicBool) -> io::Result<()> {
        if self.verify_draft(saved.id, enc, encrypted || saved.encrypted, cancel)? != saved {
            return Err(invalid());
        }
        Ok(())
    }

    /// Only read reused content if rotating out this slot would discard
    /// the last reference to a different revision of the same document.
    pub(super) fn needs_fallback(&self, old: &Session, current: &Session, next: &Session, unverified: &Unverified) -> io::Result<bool> {
        if unverified.0.is_empty() {
            return Ok(false);
        }
        let key = |e: &Entry| (e.path.as_deref().map(path_key), e.path.is_none().then_some(e.untitled));
        // If the rename and a new revision were published together, neither
        // surviving generation has the old name. A full file ID on the same
        // volume is a reason to verify the draft, never proof of its contents.
        let identity = |e: &Entry| e.path.as_ref().and_then(|_| e.stamp?.identity);
        let kept: HashSet<_> = current.tabs.iter().chain(&next.tabs).filter_map(|e| e.backup).collect();
        let mut retired_ids = HashSet::new();
        let mut retired = HashSet::new();
        let mut retired_files = HashSet::new();
        for e in &old.tabs {
            let Some(id) = e.backup.filter(|id| !kept.contains(id)) else { continue };
            retired_ids.insert(id);
            retired.insert(key(e));
            if let Some(file) = identity(e) {
                retired_files.insert(file);
            }
        }
        if retired.is_empty() {
            return Ok(false);
        }
        // Both name and file identity can change in a cross-volume
        // move. The hint can only require extra verification of a live
        // draft. Never open a file by that hint or use it to skip a check.
        let related = |e: &Entry| {
            e.previous_backup.is_some_and(|id| retired_ids.contains(&id))
                || identity(e).is_some_and(|file| retired_files.contains(&file))
                || retired.contains(&key(e))
        };
        // A move changes the path without loading the draft. Match the
        // same backup ID under both its current and its incoming name.
        let previous_matches: HashSet<_> = current
            .tabs
            .iter()
            .filter_map(|e| e.backup.filter(|id| unverified.0.contains_key(id) && related(e)))
            .collect();
        for e in &next.tabs {
            let Some(id) = e.backup else { continue };
            let Some(PendingCheck { cancel, receipt }) = unverified.0.get(&id) else { continue };
            if !previous_matches.contains(&id) && !related(e) {
                continue;
            }
            check_cancel(cancel)?;
            let Some(enc) = e.enc else { return Ok(true) };
            let encrypted = e.stamp.is_some_and(|s| s.encrypted);
            let checked = match receipt {
                Some(saved) => self.check_backup_while(*saved, enc, encrypted, cancel),
                None => self.verify_draft(id, enc, encrypted, cancel).map(|_| ()),
            };
            match checked {
                Ok(()) => check_cancel(cancel)?,
                // A cancelled check is not evidence of damage. Do not
                // rotate, create an archive, or touch either generation.
                Err(e) if e.kind() == io::ErrorKind::Interrupted => return Err(e),
                Err(_) => return Ok(true),
            }
        }
        Ok(false)
    }

    pub fn clean_backups(&self) -> io::Result<()> {
        self.clean_except(BatchFiles::default())
    }

    pub fn clean_except(&self, batch: BatchFiles) -> io::Result<()> {
        let dir = match Backups::at(self, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            result => result?,
        };
        let sessions = self.generations()?;
        if self.generation.is_some_and(|n| n > 1) && sessions.len() < 2 {
            return Err(io::Error::other("缺少前一代工作階段，已暫停清理備份"));
        }
        // Validate every reference before retiring anything, including
        // copies shared by both generations. Never scan large contents here.
        let mut keep = batch.reused;
        keep.extend(batch.attempted);
        for entry in sessions.iter().flat_map(|s| &s.tabs) {
            let Some(id) = entry.backup else { continue };
            let key = Key::Draft(id);
            let mut header = dir.open(&key.name(), false)?;
            let (saved, _) = inspect(&mut header, key, entry.stamp.is_some_and(|s| s.encrypted))?;
            keep.insert(key);
            if let Some(base) = saved.base {
                dir.open_base(base, saved.encrypted)?;
                keep.insert(Key::Copy(base.id));
            }
        }
        // Set-aside records protect what they name, not everything else.
        let (mut known, mut copies_safe) = (true, true);
        for (_, record) in self.archived()? {
            let Some(record) = record else {
                known = false;
                continue;
            };
            for id in record.tabs.iter().filter_map(|e| e.backup) {
                let key = Key::Draft(id);
                if !keep.insert(key) {
                    continue;
                }
                match dir.open(&key.name(), false).and_then(|mut file| inspect(&mut file, key, false)) {
                    Ok((saved, _)) => keep.extend(saved.base.map(|b| Key::Copy(b.id))),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    // Which copy it needs cannot be told.
                    Err(_) => copies_safe = false,
                }
            }
        }
        dir.collect(&keep, known, &mut self.since.borrow_mut().fresh, copies_safe)
    }

    /// Remove what a checkpoint created for a record that was definitely
    /// not published: no generation, old or new, can name these files.
    /// One that cannot be removed now is left to the next cleanup.
    pub fn discard(&self, batch: BatchFiles) {
        let Ok(dir) = Backups::at(self, false) else { return };
        let mut copies_safe = !batch.uncertain_draft;
        let mut made = batch.created;
        made.sort_unstable_by_key(|k| matches!(k, Key::Copy(_)));
        for key in made {
            if !copies_safe && matches!(key, Key::Copy(_)) {
                break;
            }
            let removed = dir.open(&key.name(), true).and_then(|mut file| {
                inspect(&mut file, key, false)?;
                delete(&file)
            });
            if removed.is_ok() {
                self.since.borrow_mut().fresh.remove(&key);
            } else if matches!(key, Key::Draft(_)) {
                copies_safe = false;
            }
        }
    }

    /// Only for the startup notice when there are set-aside records.
    /// Use directory metadata, not a read of every draft or its base.
    pub(super) fn backup_bytes(&self) -> io::Result<u64> {
        let dir = match Backups::at(self, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
            result => result?,
        };
        let mut bytes = 0u64;
        // Only metadata is accumulated. The collector's queue limit
        // must not prevent a size notice on the next startup.
        for entry in fs::read_dir(&dir.path)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.to_str().and_then(|n| Key::parse(n.strip_suffix(".part").unwrap_or(n))).is_some() {
                let meta = entry.metadata()?;
                if !meta.is_file() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
                    return Err(invalid());
                }
                bytes = bytes.checked_add(meta.len()).ok_or_else(invalid)?;
            }
        }
        Ok(bytes)
    }

    /// This is a count of names for a manual check, not a claim that
    /// an unfinished part or even a complete-looking draft is restorable.
    pub fn left_backups(&self) -> io::Result<Remaining> {
        let mut left = Remaining { folder: self.folder.path.join(FOLDER), ..Default::default() };
        let dir = match Backups::at(self, false) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(left),
            result => result?,
        };
        for entry in fs::read_dir(&dir.path)? {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            let part = name.strip_suffix(".part");
            let Some(key) = Key::parse(part.unwrap_or(name)) else { continue };
            let count = match key {
                _ if part.is_some() => &mut left.parts,
                Key::Draft(_) => &mut left.drafts,
                Key::Copy(_) => &mut left.copies,
            };
            *count = count.checked_add(1).ok_or_else(invalid)?;
        }
        Ok(left)
    }

    /// Whether an attempt to encrypt failed because this computer or the
    /// disk holding the backups cannot, and not for some passing reason.
    pub fn cannot_encrypt(&self, e: &io::Error) -> bool {
        if explicitly_no_efs(e) {
            return true;
        }
        let dir = match Backups::at(self, false) {
            Ok(dir) => Some(dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(_) => return false,
        };
        // A missing child inherits the pinned parent's volume. A link or
        // an unreadable child is never evidence that EFS is unavailable.
        let folder = dir.as_ref().map_or(&self.folder._pins[1], |d| &d.folder);
        let mut flags = 0;
        // SAFETY: the handle is live and only the flags result is requested.
        let asked = unsafe {
            GetVolumeInformationByHandleW(HANDLE(folder.as_raw_handle()), None, None, None, Some(&mut flags), None)
        };
        asked.is_ok() && flags & FILE_SUPPORTS_ENCRYPTION == 0
    }
}

fn explicitly_no_efs(e: &io::Error) -> bool {
    const NO_EFS: [u32; 3] = [ERROR_NO_EFS.0, ERROR_VOLUME_NOT_SUPPORT_EFS.0, ERROR_EFS_DISABLED.0];
    e.raw_os_error().is_some_and(|code| NO_EFS.contains(&(code as u32)))
}

#[cfg(test)]
mod tests;

#[test]
fn only_explicit_efs_unavailability_counts_without_volume_evidence() {
    for code in [ERROR_NO_EFS, ERROR_VOLUME_NOT_SUPPORT_EFS, ERROR_EFS_DISABLED] {
        assert!(explicitly_no_efs(&io::Error::from_raw_os_error(code.0 as i32)));
    }
    for code in [5, 32, 112, 6000, 6006] {
        assert!(!explicitly_no_efs(&io::Error::from_raw_os_error(code)));
    }
    assert!(!explicitly_no_efs(&io::Error::other("no result")));
}
