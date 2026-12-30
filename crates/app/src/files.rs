//! Opening, copying, watching and saving. All disk I/O runs off the UI thread.
pub mod store;
pub mod operations;
mod access;
mod efs;
mod save_link;
mod streams;
mod transform;
pub use transform::{converted, local_copy};

use fastedit_core::encoding::detect;
use crate::background;
use crate::protection::Protection;
use fastedit_core::source::{open_shared, PAGE};
use fastedit_core::{filelist, watchplan};
use fastedit_core::{Access, Enc, Snapshot, Source, SMALL_FILE};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::io::Read;
use std::cell::Cell;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::*;

/// What tells one version of a file from another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub len: u64,
    pub modified: u64,
    pub id: (u32, u64),
    pub identity: Option<(u64, [u8; 16])>,
    /// EFS encryption; whatever is written from this file must be encrypted too.
    pub encrypted: bool,
}
fn new_id() -> io::Result<[u8; 16]> {
    // SAFETY: no arguments or COM object lifetimes.
    Ok(unsafe { windows::Win32::System::Com::CoCreateGuid()? }.to_u128().to_be_bytes())
}

fn information(f: &File) -> io::Result<BY_HANDLE_FILE_INFORMATION> {
    let mut i = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the file owns its handle and the output structure is live.
    unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.map_err(store::win32_error)?;
    Ok(i)
}

impl Stamp {
    pub fn of(f: &File) -> io::Result<Stamp> {
        let m = f.metadata()?;
        let id = match information(f) {
            Ok(i) => (i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64),
            Err(_) => (0, 0),
        };
        Ok(Stamp { len: m.len(), modified: m.last_write_time(), id, identity: long_id(f), encrypted: is_encrypted(&m) })
    }
    pub fn of_path(p: &Path) -> io::Result<Stamp> {
        Stamp::of(&open_shared(p)?)
    }
    /// As `of_path`, for watching and telling files apart, which read nothing.
    pub fn peek(p: &Path) -> io::Result<Stamp> {
        Self::probe(p, false)
    }
    pub(crate) fn probe(p: &Path, local_only: bool) -> io::Result<Stamp> {
        Stamp::of(&open_to_ask(p, local_only)?)
    }

    /// A reason to check two names, never proof they refer to one file.
    pub(crate) fn identity_hint(&self, other: &Self) -> bool {
        (usable_index(self.id) && self.id == other.id)
            || (self.identity == other.identity
                && self
                    .identity
                    .is_some_and(|(volume, id)| usable_long_id(volume, id).is_some()))
    }
}

fn is_encrypted(m: &std::fs::Metadata) -> bool {
    m.file_attributes() & FILE_ATTRIBUTE_ENCRYPTED.0 != 0
}

/// Opens a new file (`o` must say `create_new`). If it has to be encrypted, that is
/// confirmed before anything is written; otherwise the empty file is removed again.
fn create(o: &mut OpenOptions, p: &Path, encrypted: bool) -> io::Result<File> {
    #[cfg(test)]
    if encrypted {
        interruption::at(interruption::Point::Encrypt)?;
    }
    #[cfg(not(test))]
    let ask = encrypted;
    // Tests stand in for a system that silently ignores the request.
    #[cfg(test)]
    let ask = encrypted && !tests::IGNORE_ENCRYPTION.get();
    if ask {
        o.attributes(FILE_ATTRIBUTE_ENCRYPTED.0);
    }
    let f = match o.open(p) {
        Err(e) if encrypted && e.kind() != io::ErrorKind::PermissionDenied => {
            return Err(io::Error::new(e.kind(), format!("這份內容來自加密的檔案，但無法建立加密的檔案：{e}")));
        }
        r => r?,
    };
    if encrypted && !f.metadata().is_ok_and(|m| is_encrypted(&m)) {
        // Only the just-created, still-empty file may be removed. The
        // path might already have been reused after DELETE_ON_CLOSE.
        let _ = delete(&f);
        return Err(io::Error::other("這份內容來自加密的檔案，但這個位置無法建立加密的檔案，已停止以免內容以未加密的方式留在磁碟"));
    }
    Ok(f)
}

/// A missing network name can also arrive as NotFound. It cannot tell
/// us whether a file exists, or whether it now needs encryption.
fn is_missing(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::NotFound && !e.raw_os_error().is_some_and(watchplan::unreachable)
}

fn if_present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    #[cfg(test)]
    let result = interruption::at(interruption::Point::Inspect).and(result);
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if is_missing(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Whether a private copy has to be encrypted: the file may have been encrypted after it
/// was opened. If it is gone by now, what was seen when it was opened still counts.
pub fn must_encrypt(opened: Option<Stamp>, path: Option<&Path>, local_only: bool) -> io::Result<bool> {
    let now = match path {
        Some(p) => if_present(Stamp::probe(p, local_only))?,
        None => None,
    };
    Ok([opened, now].into_iter().flatten().any(|s| s.encrypted))
}

/// Save As may rescue a document whose original is missing or offline.
/// None requests a notice and retains the previously known requirement.
/// Unlike a missing source, an untitled document needs no such notice.
pub(crate) fn save_source_encryption(path: Option<&Path>, local_only: bool) -> io::Result<Option<bool>> {
    let Some(path) = path else { return Ok(Some(false)) };
    let result = Stamp::probe(path, local_only);
    #[cfg(test)]
    let result = interruption::at(interruption::Point::SourceEncryption).and(result);
    match if_present(result) {
        Ok(current) => Ok(current.map(|stamp| stamp.encrypted)),
        Err(e) if e.raw_os_error().is_some_and(watchplan::unreachable) => Ok(None),
        Err(e) => Err(e),
    }
}

pub struct Opened {
    /// Only large files on a verified fixed volume qualify for read-ahead.
    pub prefetch_tail: bool,
    pub path: PathBuf,
    pub local_only: bool,
    pub stamp: Stamp,
    pub source: Arc<Source>,
    /// Covers every byte read on first open, including those beyond the encoding sample.
    pub head_hash: Option<[u8; 32]>,
    pub enc: Enc,
    /// The head was plain ASCII, so the encoding may still turn out differently.
    pub guess: bool,
    /// Marked read-only on disk.
    pub readonly: bool,
}

impl Opened {
    /// A log viewer may jump to the end before indexing even one batch.
    /// Queue one normal page on the existing reader, ahead of the scan.
    pub fn warm_tail(&self, foreground: bool) {
        if foreground && self.prefetch_tail && self.source.len() > SMALL_FILE {
            let _ = self.source.chunk(self.source.len() - 1, Access::Cached);
        }
    }
}

pub(crate) fn fixed_drive(path: &Path) -> bool {
    use std::path::{Component, Prefix};
    let Some(root) = path.ancestors().last() else { return false };
    let drive = matches!(root.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)));
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: wide provides a terminated drive root for this call only.
    drive && unsafe { GetDriveTypeW(PCWSTR(wide(root).as_ptr())) } == DRIVE_FIXED
}

pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8)
}
/// Indexing leaves one core to the screen.
fn index_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).saturating_sub(1).clamp(1, 8)
}

/// The full path, if it can only be a file on a disk or a share: no devices, pipes or streams.
pub fn disk_path(p: &Path) -> io::Result<PathBuf> {
    use std::path::{Component, Prefix};
    let no = || io::Error::new(io::ErrorKind::InvalidInput, "只能開啟磁碟或網路資料夾裡的一般檔案");
    let full = std::path::absolute(p)?;
    let mut parts = full.components();
    let Some(Component::Prefix(x)) = parts.next() else { return Err(no()) };
    match x.kind() {
        Prefix::Disk(_) | Prefix::VerbatimDisk(_) => {}
        Prefix::UNC(_, share) | Prefix::VerbatimUNC(_, share) => {
            if ["pipe", "mailslot"].iter().any(|s| share.eq_ignore_ascii_case(s)) {
                return Err(no());
            }
        }
        _ => return Err(no()),
    }
    if parts.any(|c| c.as_os_str().encode_wide().any(|u| u == b':' as u16)) {
        return Err(no());
    }
    Ok(full)
}
fn open_regular(p: &Path) -> io::Result<File> {
    regular(open_shared(p)?)
}

#[cfg(feature = "bench")]
pub(crate) fn rotate_sample(file: &File, to: &Path) -> io::Result<()> {
    store::rename(file, to, false)
}
/// Opens to ask about a file only. Asking for its attributes breaks no other program's
/// oplock and cannot run into anyone's sharing mode.
fn open_to_ask(p: &Path, local_only: bool) -> io::Result<File> {
    if local_only {
        return crate::instance::local::shared(p, false);
    }
    regular(attribute_options().open(disk_path(p)?)?)
}
fn attribute_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    // SECURITY_IDENTIFICATION, as for `open_shared`.
    o.access_mode(FILE_READ_ATTRIBUTES.0).share_mode(1 | 2 | 4).security_qos_flags(1 << 16);
    o
}

/// For a background operation already allowed to open this path. Check
/// the root, never a missing parent or another share named in a link.
pub(crate) fn root_available(path: &Path, local_only: bool) -> bool {
    if local_only {
        return crate::instance::local::root_available(path);
    }
    let Ok(full) = disk_path(path) else { return false };
    let Some(root) = full.ancestors().last() else { return false };
    attribute_options().custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(root)
        .and_then(|f| f.metadata()).is_ok_and(|m| m.is_dir())
}
fn disk_handle(file: &File) -> bool {
    // SAFETY: the file owns its live handle.
    unsafe { GetFileType(HANDLE(file.as_raw_handle())) == FILE_TYPE_DISK }
}

pub(crate) fn regular(f: File) -> io::Result<File> {
    if !disk_handle(&f) || !f.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "這不是一般檔案"));
    }
    Ok(f)
}

fn open_document(path: &Path, local_only: bool) -> io::Result<File> {
    if !local_only {
        return open_regular(path);
    }
    let file = crate::instance::local::shared(path, true)?;
    outside_private(&file)?;
    Ok(file)
}

/// Reads just enough to show the first screen.
#[cfg(test)]
pub fn open(path: &Path, on_page: Arc<dyn Fn() + Send + Sync>) -> io::Result<Opened> {
    open_scoped(path, on_page, false)
}

pub fn open_scoped(path: &Path, on_page: Arc<dyn Fn() + Send + Sync>, local_only: bool) -> io::Result<Opened> {
    let full = disk_path(path)?;
    let path = full.as_path();
    let file = open_document(path, local_only)?;
    let stamp = Stamp::of(&file)?;
    let readonly = file.metadata()?.permissions().readonly();
    let prefetch = stamp.len > SMALL_FILE && fixed_drive(path);
    let can_reopen = !local_only && stamp.identity.is_some();
    let device = (prefetch || can_reopen).then(|| real_path(&file).ok()).flatten();
    let prefetch_tail = prefetch && device.as_ref().is_some_and(|p| crate::instance::local::same_volume(path, p));
    let source = match device.filter(|p| can_reopen && p.to_str().is_some()) {
        Some(original) => Source::from_checked(path, file, stamp.len, on_page, move |candidate| {
            reconnects(stamp, &original, candidate)
        }),
        None => Source::from_pinned(path, file, stamp.len, on_page),
    };
    let page = if stamp.len == 0 {
        None
    } else {
        Some(source.chunk(0, Access::Block).ok_or(io::ErrorKind::UnexpectedEof)?)
    };
    let head = page.as_deref().unwrap_or_default();
    let found = fastedit_core::detect_prefix(head, 64 * 1024);
    let head_hash = if !head.is_empty() && stamp.len <= SMALL_FILE { Some(crate::memory::sha256(head)?) } else { None };
    Ok(Opened { prefetch_tail, path: path.to_owned(), local_only, stamp, source, head_hash, enc: found.unwrap_or(Enc::Utf8), guess: found.is_none(), readonly })
}

/// Text origin and first observed line ending, from the same source as the view.
pub fn header(s: &Snapshot, access: Access) -> Option<(u64, bool)> {
    let head = s.read(0, s.len().min(65536), access)?;
    let enc = s.enc;
    let u = enc.unit();
    let crlf = match enc.after_nth_newline(&head, 1) {
        Some(i) if i >= 2 * u => enc.decode(&head[i - 2 * u..i]).text.first() == Some(&13),
        Some(_) => false,
        None => s.base().and_then(|source| source.index()?.first_crlf).unwrap_or(true),
    };
    Some((s.signature().unwrap_or_else(|| enc.bom(&head) as u64), crlf))
}

pub enum Scan {
    /// The file is indexed; small files are in memory too.
    Done { enc: Enc, stray: bool },
    Failed,
}
/// Loads (small files), indexes, and checks the encoding guess against the whole file.
pub fn scan(o: &Opened, cancel: &AtomicBool, progress: &(dyn Fn(u64) + Sync)) -> Scan {
    let small = o.stamp.len <= SMALL_FILE;
    if small {
        let verify = |full: &[u8]| {
            if let Some(expected) = o.head_hash {
                if crate::memory::sha256(&full[..full.len().min(PAGE)])? != expected {
                    return Err(io::ErrorKind::InvalidData.into());
                }
            }
            // Validate the name before publishing bytes to the screen, even
            // when an identical replacement has the same initial contents.
            if Stamp::probe(&o.path, o.local_only)? != o.stamp {
                return Err(io::ErrorKind::InvalidData.into());
            }
            Ok(())
        };
        if o.source.load_all_checked(cancel, verify).is_err() {
            return Scan::Failed;
        }
    }
    if !o.source.build_index(o.enc, index_threads(), cancel, progress) {
        return Scan::Failed;
    }
    let Some(at) = o.source.not_utf8().filter(|_| o.enc == Enc::Utf8) else {
        return Scan::Done { enc: o.enc, stray: false };
    };
    if !o.guess {
        return Scan::Done { enc: o.enc, stray: true };
    }
    let mut b = vec![0; (o.stamp.len - at).min(256 * 1024) as usize];
    let sample = o.source.read_at(at, &mut b);
    #[cfg(test)]
    let sample = interruption::at(interruption::Point::ScanSample).and(sample);
    if sample.is_err() {
        return Scan::Failed;
    }
    let enc = detect(&b).unwrap_or(Enc::Utf8);
    // A newline is one 0x0A byte in all of these, so the index stays valid.
    let enc = if enc.unit() == 1 { enc } else { Enc::Utf8 };
    // A long ambiguous run must also have character boundaries for the
    // final decoder, even when the first sample was plain ASCII.
    if enc != o.enc && !o.source.build_index(enc, index_threads(), cancel, &|_| {}) {
        return Scan::Failed;
    }
    Scan::Done { enc, stray: enc == Enc::Utf8 }
}

#[cfg(test)]
std::thread_local! {
    pub(crate) static APP_DATA_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static TEST_APP_DATA: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(crate) fn with_test_data<T>(base: &Path, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<PathBuf>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_APP_DATA.set(self.0.take());
        }
    }
    let _restore = Restore(TEST_APP_DATA.replace(Some(base.to_owned())));
    run()
}

#[cfg(test)]
fn local_app_data() -> io::Result<PathBuf> {
    APP_DATA_LOOKUPS.set(APP_DATA_LOOKUPS.get() + 1);
    if let Some(base) = TEST_APP_DATA.with_borrow(Clone::clone) {
        return Ok(base);
    }
    // A newly spawned worker does not inherit thread-local overrides.
    // No test process, including a cleanup worker, uses the user's data.
    static BASE: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    let root = BASE.get_or_init(|| {
        let root = crate::session::tests::test_root().join(format!("fe-app-data-{}", unique()));
        let access = access::Descriptor::test_directory().unwrap();
        // SAFETY: the name and the descriptor outlive the call. Only a
        // newly created test directory receives these access rights.
        unsafe { CreateDirectoryW(PCWSTR(wide(&root).as_ptr()), Some(&access.attributes())) }.unwrap();
        root
    });
    Ok(root.clone())
}

#[cfg(not(test))]
fn local_app_data() -> io::Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};
    #[cfg(feature = "test-hooks")]
    if let Some(base) = std::env::var_os("FASTEDIT_TEST_APPDATA") {
        return Ok(base.into());
    }
    // SAFETY: on success the shell provides a terminated, allocated
    // Windows name. Copy its native code units before releasing it.
    unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None)?;
        let path = std::ffi::OsString::from_wide(p.as_wide());
        CoTaskMemFree(Some(p.0 as _));
        Ok(path.into())
    }
}
#[cfg(test)]
fn data_dir() -> io::Result<PathBuf> {
    let dir = local_app_data()?.join("FastEdit");
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// Where a handle really is, after every link on the way has been followed. An NT device
/// path: only for comparing with another result of this, never to open or to show.
pub(crate) fn real_path(f: &File) -> io::Result<PathBuf> {
    // Not a drive letter name: a volume may have none, or one the mount manager does not know.
    final_name(f, VOLUME_NAME_NT)
}

fn final_name(f: &File, flags: GETFINALPATHNAMEBYHANDLE_FLAGS) -> io::Result<PathBuf> {
    // SAFETY: the file and buffer live through each synchronous call.
    read_final_name(|buf| unsafe { GetFinalPathNameByHandleW(HANDLE(f.as_raw_handle()), buf, flags) })
}

fn read_final_name(mut read: impl FnMut(&mut [u16]) -> u32) -> io::Result<PathBuf> {
    let mut buf = vec![0; 32 * 1024];
    for attempt in 0..2 {
        let n = read(&mut buf) as usize;
        if n == 0 {
            return Err(io::Error::last_os_error());
        }
        if n < buf.len() {
            return Ok(std::ffi::OsString::from_wide(&buf[..n]).into());
        }
        // An insufficient buffer returns a size including the terminator,
        // not a last-error code. Bound even a changing name to one retry.
        if attempt == 0 && n <= 64 * 1024 {
            buf.resize(n.max(buf.len() + 1), 0);
        } else {
            break;
        }
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, "無法取得完整檔案路徑"))
}

/// Expected device path to a private file or folder. The base can be redirected.
fn private_path(base: &Path, kind: &str) -> io::Result<PathBuf> {
    let mut o = OpenOptions::new();
    o.access_mode(FILE_READ_ATTRIBUTES.0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0);
    Ok(real_path(&o.open(base)?)?.join("FastEdit").join(kind))
}
fn same_path(a: &Path, b: &Path) -> bool {
    a.as_os_str().eq_ignore_ascii_case(b.as_os_str())
}
/// Deletes the file behind this handle, whatever its path leads to by now. It
/// is the handle's disposition (not FILE_FLAG_DELETE_ON_CLOSE): set while a
/// temporary file is written, a killed writer leaves no partial content behind.
pub(crate) fn delete(f: &File) -> io::Result<()> {
    disposition(f, true)
}
/// Takes back `delete` while the handle is still open. A mark that is still
/// there afterwards is an error: the file would vanish after being published.
pub(crate) fn spare(f: &File) -> io::Result<()> {
    #[cfg(test)]
    let take_back = !tests::KEEP_MARK.get();
    #[cfg(not(test))]
    let take_back = true;
    if take_back {
        disposition(f, false)?;
    }
    // A file system that cannot tell is taken at its word, as before.
    if delete_pending(f) == Some(true) {
        return Err(io::Error::other("無法取消暫存檔的刪除標記，沒有存檔"));
    }
    Ok(())
}
fn delete_pending(f: &File) -> Option<bool> {
    let mut i = FILE_STANDARD_INFO::default();
    let size = std::mem::size_of_val(&i) as u32;
    // SAFETY: the file owns its handle and the structure outlives the call.
    unsafe { GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileStandardInfo, &mut i as *mut _ as _, size) }.ok()?;
    Some(i.DeletePending)
}
fn disposition(f: &File, delete: bool) -> io::Result<()> {
    let i = FILE_DISPOSITION_INFO { DeleteFile: delete };
    let size = std::mem::size_of_val(&i) as u32;
    // SAFETY: the file owns its handle and the structure outlives the call.
    unsafe { SetFileInformationByHandle(HANDLE(f.as_raw_handle()), FileDispositionInfo, &i as *const _ as _, size) }
        .map_err(store::win32_error)?;
    Ok(())
}
/// Creates a new file in a private folder under `base` (`o` as for `create`, with the right
/// to delete) and makes sure it landed there, before any content goes in.
fn create_private(base: &Path, kind: &str, name: &str, o: &mut OpenOptions, encrypted: bool) -> io::Result<(File, PathBuf)> {
    let folder = store::PrivateFolder::open(base, kind, true)?;
    let path = folder.path.join(name);
    let f = create(o, &path, encrypted)?;
    let there = real_path(&f).map(|actual| same_path(&actual, &folder.expected.join(name)));
    if matches!(there, Ok(true)) {
        return Ok((f, path));
    }
    let _ = delete(&f);
    let why = there.err().map_or_else(|| "它指向了別的位置（可能是資料夾連結）".into(), |e| format!("無法確認它的實際位置：{e}"));
    Err(io::Error::other(format!(
        "不能使用 FastEdit 的私用資料夾 {}：{why}。為免內容寫到別處，已停止。請檢查這個資料夾和它的上一層 FastEdit，若是連結請改名或移除，再試一次",
        folder.path.display()
    )))
}

/// Removes private copies left by a crash or power loss.
pub fn tidy() {
    if let Ok(base) = local_app_data() {
        tidy_copies(&base);
    }
}
fn tidy_copies(base: &Path) {
    let Ok(folder) = store::PrivateFolder::open(base, "copies", false) else { return };
    for f in std::fs::read_dir(&folder.path).into_iter().flatten().flatten() {
        let name = f.file_name();
        if name.to_str().is_some_and(is_copy_name) {
            // Anything that cannot be confirmed and removed stays.
            let _ = remove_copy(&f.path(), &folder.expected.join(&name));
        }
    }
}
/// Checks and deletes through one handle, so nothing can be swapped in between.
fn remove_copy(path: &Path, want: &Path) -> io::Result<()> {
    // A copy in use by another window cannot be opened exclusively.
    let f = OpenOptions::new()
        .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
        .share_mode(0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(path)?;
    let other = FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0;
    if f.metadata()?.file_attributes() & other == 0 && same_path(&real_path(&f)?, want) {
        delete(&f)?;
    }
    Ok(())
}
pub(crate) fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    format!("{:x}-{:x}-{:x}", std::process::id(), t, N.fetch_add(1, Ordering::Relaxed))
}
/// The name of a private copy. `is_copy_name` must accept exactly what this makes.
fn copy_name() -> String {
    format!("{}.tmp", unique())
}
fn is_copy_name(name: &str) -> bool {
    let Some(stem) = name.strip_suffix(".tmp") else { return false };
    let mut parts = stem.split('-');
    for digits in [8, 16, 16] {
        let Some(p) = parts.next() else { return false };
        if p.is_empty()
            || p.len() > digits
            || (p.len() > 1 && p.starts_with('0'))
            || !p.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
        {
            return false;
        }
    }
    parts.next().is_none()
}

/// Opaque, in-memory identity of the original owner named by a consent.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OwnerSid(String);

#[cfg(test)]
impl OwnerSid {
    pub(crate) fn example() -> Self {
        Self("S-1-5-21-1-2-3-4".into())
    }
}

pub enum SaveError {
    /// The file on disk is no longer the one that was opened.
    Changed,
    /// The target is open in another tab under this or another name.
    OpenElsewhere,
    /// It may be, and that cannot be told.
    MaybeElsewhere,
    /// It may be, and where the other one is did not answer in time.
    NoAnswer,
    /// A safe replacement is impossible. Keep both the original and the edits.
    NoTemp(io::Error),
    /// The file is someone else's and replacing it makes it the current
    /// user's: ask first. Nothing was changed. Holds the expected version.
    Owner(Option<Box<FileVersion>>, OwnerSid),
    /// A source lookup failed for a reason other than absence or disconnection.
    SourceEncryption(io::Error),
    /// Publication may have reached the destination. Do not retry or
    /// assume either version is on disk until the user checks it. Holds the
    /// name of the temporary file, which may have been left behind.
    Unconfirmed(io::Error, String),
    Io(io::Error),
}
impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e)
    }
}

/// How long to wait for files to say which they are.
const IDENTIFY: Duration = Duration::from_secs(2);

/// The 128-bit identity, where the system and the file system have one.
fn long_id(f: &File) -> Option<(u64, [u8; 16])> {
    let mut i = FILE_ID_INFO::default();
    let size = std::mem::size_of_val(&i) as u32;
    unsafe { GetFileInformationByHandleEx(HANDLE(f.as_raw_handle()), FileIdInfo, &mut i as *mut _ as _, size) }.ok()?;
    usable_long_id(i.VolumeSerialNumber, i.FileId.Identifier)
}

fn usable_long_id(volume: u64, id: [u8; 16]) -> Option<(u64, [u8; 16])> {
    (volume != 0 && volume != u64::MAX && id != [0; 16] && id != [0xff; 16]).then_some((volume, id))
}

fn usable_index(id: (u32, u64)) -> bool {
    !matches!(id.0, 0 | u32::MAX) && !matches!(id.1, 0 | u64::MAX)
}

/// Preserve unpaired UTF-16 code units. Only display strings may replace them.
pub(crate) fn name_key(p: &Path) -> std::ffi::OsString {
    p.to_str().map_or_else(|| p.as_os_str().to_owned(), |s| filelist::path_key(s).into())
}

fn compare_locations(by_id: Option<bool>, a: &Path, b: &Path) -> Option<bool> {
    match (a.to_str(), b.to_str()) {
        (Some(a), Some(b)) => filelist::one_file(by_id, a, b),
        _ => by_id.filter(|same| !same),
    }
}

/// A disconnected handle cannot establish identity by a second query.
/// Compare against the original facts, including where the volume was.
fn reconnects(stamp: Stamp, original: &Path, candidate: &File) -> bool {
    stamp.identity.is_some()
        && disk_handle(candidate)
        && Stamp::of(candidate).is_ok_and(|now| now == stamp)
        && real_path(candidate).is_ok_and(|now| compare_locations(Some(true), original, &now) == Some(true))
}

/// Whether two open handles are of one file. Both are held while they are compared, so
/// an identity cannot have passed from a deleted file to another, as it can on FAT.
fn identical(a: &File, b: &File) -> Option<bool> {
    let by_id = match (long_id(a), long_id(b)) {
        (Some(x), Some(y)) => Some(x == y),
        _ => match (Stamp::of(a), Stamp::of(b)) {
            (Ok(x), Ok(y)) if usable_index(x.id) && usable_index(y.id) => Some(x.id == y.id),
            _ => None,
        },
    };
    match (real_path(a), real_path(b)) {
        (Ok(x), Ok(y)) => compare_locations(by_id, &x, &y),
        // Where they are cannot be told, so neither can whether a match is a copy.
        _ => by_id.filter(|&same| !same),
    }
}
/// A background identity check must keep the same path restrictions
/// as the reads it serves, even for a tab that has not loaded yet.
#[derive(Clone, PartialEq, Eq)]
pub struct Probe {
    path: PathBuf,
    local_only: bool,
}

impl Probe {
    pub fn new(path: &Path, local_only: bool) -> Self {
        Self { path: path.to_owned(), local_only }
    }

    /// Both can be opened and are certainly two files. Nothing less counts.
    pub fn certainly_another(&self, other: &Self) -> bool {
        matches!(
            (open_to_ask(&self.path, self.local_only), open_to_ask(&other.path, other.local_only)),
            (Ok(a), Ok(b)) if identical(&a, &b) == Some(false)
        )
    }

    /// A known missing file cannot be an alias. Failure to verify a
    /// location or read its attributes is not evidence of a different file.
    pub fn same_file(&self, other: &Self) -> Option<bool> {
        match (open_to_ask(&self.path, self.local_only), open_to_ask(&other.path, other.local_only)) {
            (Ok(a), Ok(b)) => identical(&a, &b),
            (a, b) => [a.err(), b.err()].iter().flatten().any(is_missing).then_some(false),
        }
    }
}
/// `same_file` of `path` and each of `others`, in order, as far as it can be told within
/// `IDENTIFY`. Ends early at the first that is the same.
pub fn which_are(path: Probe, others: Vec<Probe>) -> Vec<Option<bool>> {
    let count = others.len();
    match compare_probes(path, others, Instant::now() + IDENTIFY, Probe::same_file) {
        Ok(found) => found.into_iter().map(Option::flatten).collect(),
        Err(_) => vec![None; count],
    }
}
/// `which_are`, telling apart what was never answered (`None`) from what was answered
/// with "cannot be told" (`Some(None)`).
fn compare_probes(
    path: Probe,
    others: Vec<Probe>,
    end: Instant,
    compare: impl Fn(&Probe, &Probe) -> Option<bool> + Send + 'static,
) -> io::Result<Vec<Option<Option<bool>>>> {
    let mut found = vec![None; others.len()];
    // Keep a single deadline and one worker. Probe the target's group
    // first, then other drives before unrelated shares. A stale UNC tab
    // must not consume the whole budget ahead of a pending local alias.
    // Only the names are used for scheduling, never for identity.
    let (tx, rx) = std::sync::mpsc::channel();
    background::spawn(move || {
        let target = watchplan::group(&path.path.to_string_lossy());
        let mut order: Vec<_> = others.iter().enumerate().collect();
        order.sort_by_cached_key(|(_, p)| {
            let group = watchplan::group(&p.path.to_string_lossy());
            (group != target, watchplan::is_share(&group))
        });
        for (i, other) in order {
            if Instant::now() >= end {
                break;
            }
            let same = compare(&path, other);
            if tx.send((i, same)).is_err() || same == Some(true) {
                break;
            }
        }
    })?;
    while let Ok((i, same)) = rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        found[i] = Some(same);
        if same == Some(true) {
            break;
        }
    }
    Ok(found)
}

#[derive(Debug, PartialEq, Eq)]
pub enum Elsewhere {
    No,
    Yes,
    /// Another tab's file looks like it, and whether it is cannot be told.
    Unsure,
    /// Another tab's file looks like it, and where that one is did not answer.
    NoAnswer,
}

/// Whether `path` leads to a file that another tab has: `open` are those loaded, `loading`
/// the paths still being opened. An identity that matches is only a hint, confirmed by
/// `same_file`. If that gets no answer in time, a matching loaded file counts as `NoAnswer`
/// and nothing is written: the person can choose another name. A file still being opened
/// with an inconclusive or missing answer does not count, or one dead share
/// would stop every "save as". The destination itself must always answer.
pub fn open_elsewhere(path: &Path, open: &[(Stamp, Probe)], loading: Vec<Probe>) -> Elsewhere {
    open_elsewhere_with(path, open, loading, Instant::now() + IDENTIFY, Stamp::peek)
}

fn open_elsewhere_with(
    path: &Path,
    open: &[(Stamp, Probe)],
    loading: Vec<Probe>,
    end: Instant,
    peek: impl FnOnce(&Path) -> io::Result<Stamp> + Send + 'static,
) -> Elsewhere {
    if open.is_empty() && loading.is_empty() {
        return Elsewhere::No;
    }
    let name = path.to_owned();
    let (tx, rx) = std::sync::mpsc::channel();
    if background::spawn(move || { let _ = tx.send(peek(&name)); }).is_err() {
        return Elsewhere::NoAnswer;
    }
    let target = match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
        Ok(_) if Instant::now() >= end => return Elsewhere::NoAnswer,
        Ok(Ok(stamp)) if replacement_identity(stamp).is_err() => return Elsewhere::Unsure,
        Ok(Ok(stamp)) => stamp,
        Ok(Err(e)) if is_missing(&e) => return Elsewhere::No,
        Ok(Err(_)) => return Elsewhere::Unsure,
        Err(_) => return Elsewhere::NoAnswer,
    };
    // An external replacement changes the ID without changing the name
    // the tab holds. Probe even non-matching old IDs for positive matches,
    // without making an unrelated offline drive veto every Save As.
    let key = name_key(path);
    let (mut others, mut changed) = (Vec::new(), Vec::new());
    for (stamp, probe) in open {
        if target.identity_hint(stamp) || name_key(&probe.path) == key {
            others.push(probe.clone());
        } else {
            changed.push(probe.clone());
        }
    }
    let hinted = others.len();
    others.extend(loading);
    others.extend(changed);
    if others.is_empty() {
        return Elsewhere::No;
    }
    let Ok(found) = compare_probes(Probe::new(path, false), others, end, Probe::same_file) else {
        // No worker at all is different from one unrelated slow share.
        return Elsewhere::NoAnswer;
    };
    if found.contains(&Some(Some(true))) {
        Elsewhere::Yes
    } else if found[..hinted].contains(&None) {
        Elsewhere::NoAnswer
    } else if found[..hinted].contains(&Some(None)) {
        Elsewhere::Unsure
    } else {
        Elsewhere::No
    }
}

/// Both fields describe the exact revision published, even if typing
/// has already started on another revision by the time the UI hears back.
#[derive(Clone, Copy, Debug)]
pub struct FileVersion {
    pub stamp: Stamp,
    pub digest: Option<[u8; 32]>,
}

impl From<Stamp> for FileVersion {
    fn from(stamp: Stamp) -> Self {
        Self { stamp, digest: None }
    }
}

/// Compare the immutable saved revision with the same open handle that
/// will be checked at publication. A cancelled or expired move cannot
/// prove equality. Saves also call check_save to report the reason.
pub(crate) fn matches_snapshot(mut file: &File, stamp: Stamp, saved: &Snapshot, cancel: Option<&AtomicBool>, until: Option<Instant>) -> io::Result<bool> {
    const BLOCK: usize = 256 << 10;
    let cancelled = || cancel.is_some_and(|c| c.load(Ordering::Relaxed)) || until.is_some_and(|t| Instant::now() >= t);
    if cancelled() || saved.len() != stamp.len || replacement_stamp(file)? != stamp {
        return Ok(false);
    }
    // Each comparison owns a newly opened reader in production, but a
    // previous read on this handle must never skip the start of the file.
    std::io::Seek::rewind(&mut file)?;
    let mut disk = vec![0; BLOCK];
    let mut original = Vec::with_capacity(BLOCK);
    let mut at = 0;
    while at < saved.len() {
        if cancelled() {
            return Ok(false);
        }
        let end = (at + BLOCK as u64).min(saved.len());
        let block = &mut disk[..(end - at) as usize];
        saved.read_into(at, end, &mut original)?;
        if let Err(e) = file.read_exact(block) {
            if e.kind() == io::ErrorKind::UnexpectedEof && replacement_stamp(file)? != stamp {
                return Ok(false);
            }
            return Err(e);
        }
        if original != block {
            return Ok(false);
        }
        at = end;
    }
    Ok(!cancelled() && file.read(&mut disk[..1])? == 0 && replacement_stamp(file)? == stamp)
}

fn check_save(cancel: Option<&AtomicBool>, until: Option<Instant>) -> io::Result<()> {
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    if until.is_some_and(|end| Instant::now() >= end) {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "重試核對逾時，未取代檔案，請重新儲存"));
    }
    Ok(())
}

impl FileVersion {
    #[cfg(test)]
    pub fn capture(path: &Path, local_only: bool) -> io::Result<Option<Self>> {
        Self::capture_for(path, local_only, &AtomicBool::new(false))
    }

    /// Observe the destination before asking for consent, even for Save As.
    /// Missing is an explicit create-only decision. Other failures stop it.
    pub fn capture_for(path: &Path, local_only: bool, cancel: &AtomicBool) -> io::Result<Option<Self>> {
        check_save(Some(cancel), None)?;
        let path = disk_path(path)?;
        let file = if_present(open_document(&path, local_only))?;
        check_save(Some(cancel), None)?;
        let Some(file) = file else { return Ok(None) };
        let stamp = replacement_stamp(&file)?;
        let digest = Self::hash(&file, stamp.len, Some(cancel), None)?;
        let current = Stamp::probe(&path, local_only)?;
        replacement_identity(current)?;
        if replacement_stamp(&file)? != stamp || current != stamp {
            return Err(io::Error::other("核對時檔案已變更，請重新儲存"));
        }
        check_save(Some(cancel), None)?;
        Ok(Some(Self { stamp, digest: Some(digest) }))
    }

    /// Hash a fixed extent in bounded chunks, including large destinations.
    fn hash(file: &File, len: u64, cancel: Option<&AtomicBool>, until: Option<Instant>) -> io::Result<[u8; 32]> {
        check_save(cancel, until)?;
        let mut hash = crate::memory::Fingerprint::new()?;
        let mut buf = vec![0; len.min(1 << 20) as usize];
        let mut at = 0;
        while at < len {
            check_save(cancel, until)?;
            let n = (len - at).min(buf.len() as u64) as usize;
            fastedit_core::source::read_full_at(file, at, &mut buf[..n])?;
            hash.update(&buf[..n])?;
            at += n as u64;
            #[cfg(test)]
            if tests::CANCEL_HASH.get() {
                assert!(!cancel.unwrap().swap(true, Ordering::Relaxed), "read a block after cancellation");
            }
        }
        check_save(cancel, until)?;
        hash.finish()
    }

    fn matches(&self, file: &File, cancel: Option<&AtomicBool>, until: Option<Instant>) -> io::Result<bool> {
        if replacement_stamp(file)? != self.stamp {
            return Ok(false);
        }
        let Some(expected) = self.digest else { return Ok(true) };
        match Self::hash(file, self.stamp.len, cancel, until) {
            Ok(digest) => Ok(digest == expected && replacement_stamp(file)? == self.stamp),
            Err(e)
                if e.kind() == io::ErrorKind::UnexpectedEof && replacement_stamp(file)? != self.stamp =>
            {
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }

    pub(crate) fn matches_original(&self, path: &Path, local_only: bool, cancel: &AtomicBool) -> io::Result<bool> {
        self.matches(&open_document(&disk_path(path)?, local_only)?, Some(cancel), None)
    }
}

fn write_all(s: &Snapshot, f: &mut File, cancel: Option<&AtomicBool>) -> io::Result<Option<[u8; 32]>> {
    use crate::memory::Fingerprint;

    let (mut at, mut buf) = (0, Vec::new());
    // Draft restore can compare whole-file fingerprints only for resident
    // files. With no trustworthy digest it requires explicit confirmation.
    let mut hash = if s.len() <= SMALL_FILE { Fingerprint::new().ok() } else { None };
    while at < s.len() {
        check_save(cancel, None)?;
        let end = (at + (4 << 20)).min(s.len());
        s.read_into(at, end, &mut buf)?;
        check_save(cancel, None)?;
        f.write_all(&buf)?;
        #[cfg(test)]
        interruption::after_block(cancel)?;
        if hash.as_mut().is_some_and(|h| h.update(&buf).is_err()) {
            hash = None;
        }
        at = end;
    }
    check_save(cancel, None)?;
    #[cfg(test)]
    interruption::before_sync();
    f.sync_all()?;
    Ok(hash.and_then(|h| h.finish().ok()))
}

#[cfg(any(test, feature = "bench"))]
pub fn access_list(p: &Path) -> io::Result<String> {
    let file = OpenOptions::new().access_mode(READ_CONTROL.0).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(p)?;
    access::Descriptor::of(&file)?.text()
}

type Identity = ((u32, u64), Option<(u64, [u8; 16])>);
fn identity(f: &File) -> Option<Identity> {
    replacement_identity(Stamp::of(f).ok()?).ok()
}

/// `long_id` already discards placeholder fields. A legacy index alone
/// cannot identify the volume, and a serial number alone cannot name a file.
fn replacement_identity(stamp: Stamp) -> io::Result<Identity> {
    if stamp.identity.is_none() && !usable_index(stamp.id) {
        return Err(io::Error::other("無法確認目的檔的識別碼，請另存新檔"));
    }
    Ok((stamp.id, stamp.identity))
}

/// A failed ID lookup cannot serve as evidence of a different file.
fn replacement_stamp(file: &File) -> io::Result<Stamp> {
    let stamp = Stamp::of(file)?;
    #[cfg(test)]
    let stamp = if tests::MISSING_ID.replace(false) {
        Stamp { id: (0, 0), identity: None, ..stamp }
    } else {
        stamp
    };
    replacement_identity(stamp)?;
    Ok(stamp)
}

/// The last full check may have released the original while checking the
/// staged file. Ask about the destination name itself, not a new link's target.
fn recheck_target(
    path: &Path,
    pin: Option<&crate::instance::local::Parent>,
    original: Stamp,
) -> Result<Identity, SaveError> {
    #[cfg(test)]
    interruption::at(interruption::Point::Recheck)?;
    // Use the device path under the still-pinned parents for a restricted
    // save. Open directories too, so a changed type is distinct from an
    // access failure. Never follow the last component or read its contents.
    let opened = attribute_options()
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(pin.map_or(path, |p| p.path()));
    let file = if_present(opened)?.ok_or(SaveError::Changed)?;
    if !disk_handle(&file) {
        return Err(SaveError::Changed);
    }
    let meta = file.metadata()?;
    if !meta.is_file()
        || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            && crate::instance::local::names_another(&file)?)
    {
        return Err(SaveError::Changed);
    }
    let now = Stamp::of(&file)?;
    let verified = replacement_identity(now)?;
    if now != original {
        return Err(SaveError::Changed);
    }
    Ok(verified)
}

/// The file a name leads to now, asking for attributes only, which no sharing
/// mode refuses. `Some(None)`: there is none. `None`: that cannot be told.
fn holder(p: &Path) -> Option<Option<Identity>> {
    #[cfg(test)]
    if interruption::at(interruption::Point::Verify).is_err() {
        return None;
    }
    // A link's target cannot vouch for the name of a temporary file.
    // After a failed share operation even a new non-link reparse point
    // leaves the original state uncertain. Do not retry or clean up.
    match attribute_options()
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(disk_path(p).ok()?)
    {
        Ok(f) => {
            let m = f.metadata().ok()?;
            if !disk_handle(&f)
                || !m.is_file()
                || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            {
                return None;
            }
            identity(&f).map(Some)
        }
        Err(e) if is_missing(&e) => Some(None),
        Err(_) => None,
    }
}

/// Work on the newly created handle throughout. Never clean up or
/// publish a file merely because it currently has the expected name.
struct PendingFile {
    file: File,
    cleanup: bool,
}

impl Drop for PendingFile {
    fn drop(&mut self) {
        if self.cleanup {
            let _ = delete(&self.file);
        }
    }
}

impl PendingFile {
    fn created(file: File) -> Self {
        Self { file, cleanup: true }
    }

    fn new(path: &Path, encrypted: bool) -> io::Result<Self> {
        let mut o = OpenOptions::new();
        o.access_mode((FILE_GENERIC_WRITE | FILE_GENERIC_READ | WRITE_DAC | DELETE).0).create_new(true).write(true).share_mode(0);
        let file = create(&mut o, path, encrypted)?;
        Ok(Self::created(file))
    }

    fn sync(&self) -> io::Result<()> {
        #[cfg(test)]
        interruption::at(interruption::Point::Sync)?;
        self.file.sync_all()
    }

    /// An error is not proof the rename did not happen. Keep the handle
    /// open. Never reopen a name to decide what may be removed.
    fn rename(&mut self, staged: &Path, path: &Path, replace: bool) -> io::Result<()> {
        self.rename_checked(staged, path, replace, None, None)
    }

    /// A separate destination exists and the only name on our original
    /// handle is still exactly the staged name beside it.
    fn separate_from(&self, staged: &Path, path: &Path, occupied: Identity) -> bool {
        let Some(ours) = identity(&self.file) else {
            return false;
        };
        let distinct = match (ours.1, occupied.1) {
            (Some(a), Some(b)) => a != b,
            (None, None) => ours.0 != occupied.0,
            _ => false,
        };
        distinct
            && store::single_name(&self.file).is_ok_and(|now| now.as_os_str() == staged.as_os_str())
            && staged
                .file_name()
                .is_some_and(|name| holder(&path.with_file_name(name)) == Some(Some(ours)))
    }

    fn rename_checked(
        &mut self,
        staged: &Path,
        path: &Path,
        replace: bool,
        verified: Option<Identity>,
        checked: Option<File>,
    ) -> io::Result<()> {
        if !self.cleanup {
            return Err(io::Error::other("無法確認暫存檔狀態"));
        }
        #[cfg(test)]
        interruption::at(interruption::Point::BeforeRename)?;
        let shared = !crate::instance::local_disk_name(staged);
        // A document replacement already has a fresh observation. Don't
        // add another round trip between that check and the rename.
        let before = if shared {
            verified.map(Some).or_else(|| holder(path))
        } else {
            None
        };
        // A new name is already taken. Stop before asking the server to
        // rename: even an "already exists" reply can follow a lost success.
        if let (false, Some(Some(occupied))) = (replace, before) {
            self.cleanup = self.separate_from(staged, path, occupied);
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        #[cfg(test)]
        if tests::EXPECT_WRITER_DENIED.replace(false) {
            assert!(checked.is_some());
            let refused = OpenOptions::new().write(true).open(path).unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(32));
        }
        // Keep the comparison handle through the final identity query.
        // A normal replacement needs it closed before the system rename.
        drop(checked);
        self.cleanup = false;
        let result = store::rename(&self.file, path, replace);
        #[cfg(test)]
        let result = result.and_then(|()| interruption::at(interruption::Point::AfterRename));
        let Err(e) = &result else { return result };
        if !shared {
            self.cleanup = store::single_name(&self.file).is_ok_and(|now| now.as_os_str() == staged.as_os_str());
        } else if matches!(e.raw_os_error(), Some(5 | 32 | 33)) {
            // The server refused. That alone does not say nothing moved, so
            // ask again what both names lead to. Any other error, or any
            // answer that is missing, stays unconfirmed.
            let ours = identity(&self.file);
            self.cleanup = ours.is_some()
                && before.is_some_and(|was| was.is_some() == replace && holder(path) == Some(was))
                && staged.file_name().is_some_and(|name| holder(&path.with_file_name(name)) == Some(ours));
        }
        result
    }

    fn publish(
        mut self,
        staged: &Path,
        path: &Path,
        opened: Option<Stamp>,
        pin: Option<&crate::instance::local::Parent>,
        protection: &Protection,
        check: impl Fn(&File, Option<Instant>) -> Result<Option<File>, SaveError>,
    ) -> Result<Stamp, SaveError> {
        let replace = opened.is_some();
        self.sync()?;
        let stamp = Stamp::of(&self.file)?;
        protection.before_rename(stamp.encrypted)?;
        // A full first comparison can legitimately take a long time.
        // Bound only additional work, starting at the first refusal.
        let mut until = None;
        for attempt in 0..10 {
            check_save(None, until)?;
            let verified = check(&self.file, until).and_then(|checked| {
                // A queued operation can raise the requirement during a
                // comparison. Never insert this after the identity check.
                if !stamp.encrypted {
                    protection.before_rename(false)?;
                }
                check_save(None, until)?;
                let identity = opened.map(|original| recheck_target(path, pin, original)).transpose()?;
                Ok((identity, checked))
            });
            let refused = match verified {
                Err(SaveError::Io(e)) if matches!(e.raw_os_error(), Some(32 | 33)) => e,
                Err(e) => return Err(e),
                Ok((identity, checked)) => match self.rename_checked(staged, path, replace, identity, checked) {
                    Ok(()) => {
                        // The switch is confirmed. A file index can change
                        // with the name. A lost follow-up reply cannot undo
                        // the switch or trigger another attempt.
                        let current = Stamp::of(&self.file);
                        #[cfg(test)]
                        let current = interruption::at(interruption::Point::PublishedStamp).and(current);
                        // Stamp::of can also lose both ID queries while
                        // still returning metadata from the same handle.
                        return Ok(current.ok().filter(|s| replacement_identity(*s).is_ok()).unwrap_or(stamp));
                    }
                    Err(e) if !self.cleanup => {
                        let name = staged.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        return Err(SaveError::Unconfirmed(e, name));
                    }
                    Err(e) if !replace && e.kind() == io::ErrorKind::AlreadyExists => {
                        return Err(SaveError::Io(io::Error::other("目標已存在，請換一個名稱")));
                    }
                    Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33)) => e,
                    Err(e) => return Err(e.into()),
                },
            };
            if !replace || attempt == 9 {
                return Err(refused.into());
            }
            until.get_or_insert_with(|| Instant::now() + Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(50));
        }
        unreachable!()
    }
}

pub(crate) fn outside_private(f: &File) -> io::Result<PathBuf> {
    let state = private_path(&local_app_data()?, store::FOLDER)?;
    let root = state.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let resolved = real_path(f)?;
    if resolved.ancestors().skip(1).any(|parent| same_path(parent, root)) {
        return Err(io::Error::other("這是編輯器的私用資料夾，請改存到其他位置"));
    }
    Ok(resolved)
}

/// A new name never grants permission to replace an existing file, even
/// one created after the selection dialog closed.
pub fn save_new(s: &Snapshot, path: &Path, protection: &Protection) -> Result<FileVersion, SaveError> {
    save_to(s, disk_path(path)?, None, Publish::New, protection, None)
}

pub fn save_new_local(s: &Snapshot, mut pin: crate::instance::local::Parent, protection: &Protection) -> Result<FileVersion, SaveError> {
    save_to(s, pin.path().to_owned(), None, Publish::New, protection, Some(&mut pin))
}

#[cfg(test)]
pub fn save(s: &Snapshot, path: &Path, expect: Option<FileVersion>, keep_encrypted: bool) -> Result<FileVersion, SaveError> {
    let protection = Protection::new(keep_encrypted);
    match expect {
        Some(version) => save_checked(s, path, version, None, &protection, SaveOptions::default()),
        None => save_to(s, disk_path(path)?, None, Publish::Current, &protection, None),
    }
}

#[cfg(test)]
pub fn save_local(s: &Snapshot, path: &Path, expect: Option<FileVersion>, keep_encrypted: bool) -> Result<FileVersion, SaveError> {
    let protection = Protection::new(keep_encrypted);
    if let Some(version) = expect {
        let options = SaveOptions { local_only: true, ..Default::default() };
        return save_checked(s, path, version, None, &protection, options);
    }
    let mut pin = crate::instance::local::pin_for_save(path)?;
    save_to(s, pin.path().to_owned(), None, Publish::Current, &protection, Some(&mut pin))
}

#[derive(Default)]
pub(crate) struct SaveOptions<'a> {
    pub local_only: bool,
    pub owner: Option<&'a OwnerSid>,
    pub cancel: Option<&'a AtomicBool>,
}

/// A missing destination always goes through save_new or save_new_local.
pub fn save_checked(
    s: &Snapshot,
    path: &Path,
    expect: FileVersion,
    saved: Option<&Snapshot>,
    protection: &Protection,
    options: SaveOptions<'_>,
) -> Result<FileVersion, SaveError> {
    let publish = Publish::Replace { expect, owner: options.owner, cancel: options.cancel };
    if options.local_only {
        let mut pin = crate::instance::local::pin_for_save(path)?;
        save_to(s, pin.path().to_owned(), saved, publish, protection, Some(&mut pin))
    } else {
        save_to(s, disk_path(path)?, saved, publish, protection, None)
    }
}

/// EFS accepts only names. Restricted saves already own the parent chain.
fn by_name<T>(
    pin: Option<&crate::instance::local::Parent>, path: &Path, seen: &File,
    call: impl FnOnce(&Path) -> io::Result<T>,
) -> io::Result<T> {
    match pin {
        Some(pin) => pin.while_held(seen, || {
            efs::require_name(pin.path(), seen)?;
            let result = call(pin.path())?;
            efs::require_name(pin.path(), seen)?;
            Ok(result)
        }),
        None => efs::with_original(path, seen, call),
    }
}

/// What a save may do to the name it writes.
enum Publish<'a> {
    /// Only create it.
    New,
    /// The caller can authorize only the specific version and owner it observed.
    Replace { expect: FileVersion, owner: Option<&'a OwnerSid>, cancel: Option<&'a AtomicBool> },
    /// Test fixtures that exercise the writer with the version it opens.
    #[cfg(test)]
    Current,
}

/// FileBasicInfo cannot transfer these policies. Check what the newly
/// created file inherited and what is still true at publication.
fn require_storage(original: u32, replacement: u32) -> io::Result<()> {
    let policy = FILE_ATTRIBUTE_COMPRESSED | FILE_ATTRIBUTE_SPARSE_FILE | FILE_ATTRIBUTE_PINNED | FILE_ATTRIBUTE_UNPINNED;
    if (original ^ replacement) & policy.0 != 0 {
        return Err(io::Error::other("無法保留壓縮、稀疏或雲端保留設定，請另存新檔"));
    }
    Ok(())
}

/// Metadata copied from the old file but not covered by its content stamp.
fn carried(meta: &std::fs::Metadata) -> (u64, u32) {
    let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    (meta.creation_time(), meta.file_attributes() & keep.0)
}

/// Complete and verify the whole temporary file beside the target. Only
/// the last operation changes the name. Never open the original for writes.
fn save_to(
    s: &Snapshot,
    mut path: PathBuf,
    saved: Option<&Snapshot>,
    publish: Publish<'_>,
    protection: &Protection,
    local: Option<&mut crate::instance::local::Parent>,
) -> Result<FileVersion, SaveError> {
    let new_only = matches!(publish, Publish::New);
    let (expect, approval, cancel) = match publish {
        Publish::Replace { expect, owner, cancel } => (Some(expect), owner, cancel),
        Publish::New => (None, None, None),
        #[cfg(test)]
        Publish::Current => (None, None, None),
    };
    check_save(cancel, None)?;
    let keep_encrypted = protection.required();
    // Never follow links on behalf of a local-only open. Do not inspect
    // the leaf at all when publication will require a new name.
    let links = if !new_only && local.is_none() {
        save_link::resolve(&mut path)?
    } else {
        Vec::new()
    };
    let path = path.as_path();
    let current = |pin: Option<&crate::instance::local::Parent>| {
        if_present(pin.map_or_else(|| open_regular(path), |pin| pin.existing()))
    };
    // While the new file is being written, others may go on using the original,
    // also through the pinned folders. Only the last check denies them.
    let old = match local.as_deref() {
        _ if new_only => None,
        Some(pin) => if_present(pin.shared())?,
        None => current(None)?,
    };
    let opened = old.as_ref().map(replacement_stamp).transpose()?;
    if expect.is_some_and(|v| Some(v.stamp) != opened) {
        return Err(SaveError::Changed);
    }
    let meta = old.as_ref().map(|f| f.metadata()).transpose()?;
    if keep_encrypted && meta.as_ref().is_some_and(|m| !is_encrypted(m)) {
        return Err(SaveError::Io(std::io::Error::other("目標檔案沒有加密，請另存至新檔案以保留加密保護")));
    }
    let grants = match old.as_ref().zip(meta.as_ref()) {
        Some((f, m)) if is_encrypted(m) => Some(by_name(local.as_deref(), path, f, efs::Grants::read)?),
        _ => None,
    };
    // A UUID also covers the handoff from the path-based EFS creation API.
    let nonce = u128::from_be_bytes(new_id()?);
    let temporary = format!("~{nonce:032x}.fastedit-tmp");
    let tmp = path.with_file_name(&temporary);
    let rights = old.as_ref().map(access::Descriptor::of).transpose()?;
    // Set once the temporary file goes away by itself when its handle closes.
    let doomed = Cell::new(false);
    let persist = |f: &File| -> io::Result<()> {
        if doomed.get() {
            spare(f)?;
            doomed.set(false);
        }
        Ok(())
    };
    let unchanged = |local: Option<&crate::instance::local::Parent>, pending: &File, mine: Option<&access::Descriptor>, until| -> Result<Option<File>, SaveError> {
        check_save(cancel, until)?;
        // Deny writers during the byte comparison. Hold the handle until
        // the final identity, authorization and metadata checks are over.
        let mut checked = None;
        if let Some(version) = expect.filter(|v| v.digest.is_some() || saved.is_some()) {
            let opened = if let Some(pin) = local {
                pin.existing()
            } else {
                let mut options = OpenOptions::new();
                options.read(true).share_mode(FILE_SHARE_READ.0).security_qos_flags(SECURITY_IDENTIFICATION.0);
                options.open(path).and_then(regular)
            };
            let f = opened.map_err(|e| {
                // A directory can surface as access denied. Report a
                // conflict only when the name is missing or a separate
                // no-follow observation proves it has changed.
                if is_missing(&e) || (!e.raw_os_error().is_some_and(watchplan::unreachable)
                    && matches!(recheck_target(path, local, version.stamp), Err(SaveError::Changed)))
                {
                    SaveError::Changed
                } else {
                    SaveError::Io(e)
                }
            })?;
            let same = match saved {
                Some(snapshot) => matches_snapshot(&f, version.stamp, snapshot, cancel, until)?,
                None => version.matches(&f, cancel, until)?,
            };
            check_save(cancel, until)?;
            if !same {
                return Err(SaveError::Changed);
            }
            checked = Some(f);
        }
        let mut seen = None;
        if let Some(original) = &rights {
            let now = current(local)?.ok_or(SaveError::Changed)?;
            // The original keeps its own owner, whoever owns the new file.
            original.require(&now)?;
            let info = information(&now)?;
            require_storage(info.dwFileAttributes, pending.metadata()?.file_attributes())?;
            if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_READONLY.0 != 0
                || Some(replacement_stamp(&now)?) != opened
            {
                return Err(SaveError::Changed);
            }
            seen = Some(now);
        }
        if let Some(g) = &grants {
            // EFS needs both names. A change in authorization may not
            // change the write time.
            let seen = seen.as_ref().ok_or(SaveError::Changed)?;
            persist(pending)?;
            by_name(local, path, seen, |source| {
                g.verify(source, &source.with_file_name(&temporary), pending)
            })?;
        }
        let streams = if let Some(original) = &seen {
            let names = (local.is_none() && !streams::local(original)).then_some((path, tmp.as_path()));
            Some(streams::verify(original, pending, names, || check_save(cancel, until))?.ok_or(SaveError::Changed)?)
        } else {
            None
        };
        if let Some(original) = &rights {
            original.require_as(pending, mine.unwrap_or(original))?;
            #[cfg(test)]
            if tests::EXPECT_MARK.replace(false) {
                assert_eq!(delete_pending(pending), Some(true));
            }
        }
        save_link::verify(&links, path)?;
        if let (Some(checked), Some(original)) = (&streams, &seen) {
            if !checked.current(original, pending)? {
                return Err(SaveError::Changed);
            }
        }
        if let (Some(before), Some(now)) = (&meta, &seen) {
            if carried(before) != carried(&now.metadata()?) {
                return Err(SaveError::Changed);
            }
        }
        drop(seen);
        // Ordinary files need only the handle for the access check. Keep
        // the deletion mark until that check is over. Count links after the
        // mark is gone, before reopening the destination for the last time.
        persist(pending)?;
        if information(pending)?.nNumberOfLinks != 1 {
            return Err(SaveError::Io(std::io::Error::other(
                "無法確認暫存檔只有一個名稱",
            )));
        }
        // Without an original, the kernel enforces create-only publication.
        drop(streams);
        check_save(cancel, until)?;
        Ok(checked)
    };
    if meta.as_ref().is_some_and(|m| m.permissions().readonly()) {
        return Err(SaveError::Io(std::io::Error::other("這個檔案設為唯讀")));
    }
    if let Some(f) = &old {
        if information(f)?.nNumberOfLinks != 1 {
            return Err(SaveError::NoTemp(io::Error::other("無法確認這個檔案只有一個名稱（硬式連結）")));
        }
    }
    let encrypted = keep_encrypted || grants.is_some();
    let prepared = match (&grants, opened.zip(old.as_ref())) {
        (Some(g), Some((stamp, f))) => by_name(local.as_deref(), path, f, |source| {
            g.duplicate(source, &source.with_file_name(&temporary), stamp)
        }),
        _ => PendingFile::new(&tmp, encrypted),
    };
    let mut pending = match prepared {
        Ok(f) => f,
        Err(e) if meta.is_some() && e.kind() == io::ErrorKind::PermissionDenied => return Err(SaveError::NoTemp(e)),
        Err(e) => return Err(e.into()),
    };
    let f = &mut pending.file;
    let staged = outside_private(f)?;
    if let Some(m) = &meta {
        require_storage(m.file_attributes(), f.metadata()?.file_attributes())?;
    }
    let mut mine = None;
    if let Some(rights) = &rights {
        let accepted = match approval {
            Some(sid) => *sid == rights.owner_sid()?,
            None => false,
        };
        match rights.copy_to(f, accepted).map_err(SaveError::NoTemp)? {
            access::Owned::Original => {}
            access::Owned::Mine(owner) => mine = Some(owner),
            access::Owned::Ask => return Err(SaveError::Owner(expect.map(Box::new), rights.owner_sid()?)),
        }
    }
    // A killed writer then leaves nothing behind. Where the file system cannot
    // do this, the file is only removed by `PendingFile`.
    doomed.set(delete(f).is_ok());
    let digest = write_all(s, f, cancel)?;
    check_save(cancel, None)?;
    if let (Some(m), Some(original)) = (&meta, &old) {
        if local.is_some() {
            streams::copy_held(original, f, &|| persist(f), &|| check_save(cancel, None))?;
        } else {
            streams::copy_named(original, path, f, &tmp, &|| persist(f), &|| check_save(cancel, None))?;
        }
        let (created, flags) = carried(m);
        let info = FILE_BASIC_INFO {
            FileAttributes: if flags == 0 { FILE_ATTRIBUTE_NORMAL.0 } else { flags },
            CreationTime: created as i64,
            ..Default::default()
        };
        // SAFETY: the file and the fixed-size information are live for the call.
        unsafe {
            SetFileInformationByHandle(HANDLE(f.as_raw_handle()), FileBasicInfo, (&info as *const FILE_BASIC_INFO).cast(), std::mem::size_of_val(&info) as u32)
        }.map_err(store::win32_error)?;
    }
    // Make the version recorded for subsequent saves independent of the
    // time Windows would otherwise choose on final handle close.
    let time = unsafe { windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime() };
    unsafe { SetFileTime(HANDLE(f.as_raw_handle()), None, None, Some(&time)) }.map_err(store::win32_error)?;
    if f.metadata()?.len() != s.len() || (encrypted && !is_encrypted(&f.metadata()?)) {
        return Err(SaveError::Io(std::io::Error::other("無法確認新檔的長度或加密狀態，原檔未變更")));
    }
    #[cfg(test)]
    tests::try_writing(path);
    drop(old);
    #[cfg(test)]
    if tests::CHANGE_ACCESS.replace(false) {
        let file = OpenOptions::new().access_mode((READ_CONTROL | WRITE_DAC).0).open(path)?;
        access::Descriptor::private()?.copy_to(&file, false)?;
    }
    let pin = if let Some(pin) = local {
        pin.prepare_rename()?;
        Some(&*pin)
    } else {
        None
    };
    check_save(cancel, None)?;
    let stamp = pending.publish(&staged, path, opened, pin, protection, |file, until| {
        // The pinned parent now shares directory writes, so the test
        // writer can change the name just before we compare the bytes.
        #[cfg(test)]
        if let Some(directory) = tests::MOVE_ORIGINAL.take() {
            let moved = path.with_file_name("moved.original");
            std::fs::rename(path, &moved).expect("fixture could not move the original");
            assert!(moved.is_file());
            if directory {
                std::fs::create_dir(path).expect("fixture could not replace the file with a directory");
                assert!(path.is_dir());
            } else {
                assert!(!path.try_exists().unwrap());
            }
        }
        unchanged(pin, file, mine.as_ref(), until)
    })?;
    Ok(FileVersion { stamp, digest })
}

#[cfg(test)]
pub(crate) mod interruption;

#[cfg(test)]
pub(crate) fn copy_held_streams(original: &File, to: &File) -> io::Result<()> {
    streams::copy_held(original, to, &|| Ok(()), &|| Ok(()))
}

/// Dispatch a save or a checkpoint, carrying a one-shot test fault only
/// into the selected writer, never into another worker or window.
pub(crate) fn write_job(job: impl FnOnce() + Send + 'static) -> io::Result<()> {
    #[cfg(test)]
    let job = interruption::on_writer(job);
    background::spawn(job)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;
    use std::sync::Mutex;

    thread_local! {
        static CHANGE_STREAM: Cell<Option<&'static str>> = const { Cell::new(None) };
        static CHANGE_METADATA: Cell<Option<bool>> = const { Cell::new(None) };
        pub(super) static CHANGE_ACCESS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(super) static MOVE_ORIGINAL: Cell<Option<bool>> = const { Cell::new(None) };
        /// Stands in for a user who may not give a file to someone else.
        pub(super) static KEEP_OWNER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Armed with `Some`: whether another program could write the original
        /// while the new file was complete but not yet published.
        static WRITABLE: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
        /// Switch an existing link after the new data has been written.
        static REDIRECT: Cell<Option<(PathBuf, PathBuf)>> = const { Cell::new(None) };
        pub(super) static IGNORE_ENCRYPTION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Stands in for a system that leaves the deletion mark in place.
        pub(super) static KEEP_MARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        /// Arming a single ordinary save asks the final access check to
        /// verify that killing the writer would still remove its output.
        pub(super) static EXPECT_MARK: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        pub(super) static EXPECT_WRITER_DENIED: Cell<bool> = const { Cell::new(false) };
        pub(super) static MISSING_ID: Cell<bool> = const { Cell::new(false) };
        pub(super) static CANCEL_HASH: Cell<bool> = const { Cell::new(false) };
    }

    /// Restore the previous setting even if an assertion unwinds this test.
    #[must_use]
    pub(super) fn scoped<T: Default + 'static>(key: &'static std::thread::LocalKey<Cell<T>>, value: T) -> impl Drop {
        struct Restore<T: Default + 'static>(&'static std::thread::LocalKey<Cell<T>>, T);
        impl<T: Default + 'static> Drop for Restore<T> {
            fn drop(&mut self) {
                self.0.set(std::mem::take(&mut self.1));
            }
        }
        Restore(key, key.replace(value))
    }

    #[test]
    fn interrupted_save_fixtures_restore_the_previous_thread_state() {
        let outer = scoped(&WRITABLE, Some(true));
        let result = std::panic::catch_unwind(|| {
            let _owner = scoped(&KEEP_OWNER, true);
            let _ignore = scoped(&IGNORE_ENCRYPTION, true);
            let _writable = scoped(&WRITABLE, Some(false));
            let _redirect = scoped(&REDIRECT, Some(("first".into(), "second".into())));
            assert!(KEEP_OWNER.get() && IGNORE_ENCRYPTION.get());
            assert_eq!(WRITABLE.get(), Some(false));
            panic!("interrupted fixture");
        });
        assert!(result.is_err());
        assert!(!KEEP_OWNER.get() && !IGNORE_ENCRYPTION.get());
        assert!(REDIRECT.take().is_none());
        assert_eq!(WRITABLE.get(), Some(true));
        drop(outer);
        assert_eq!(WRITABLE.get(), None);
    }

    #[test]
    fn background_copy_and_cleanup_use_only_the_test_process_directory() {
        let base = local_app_data().unwrap();
        assert!(base.starts_with(crate::session::tests::test_root()));
        let second = std::thread::spawn(local_app_data).join().unwrap().unwrap();
        assert_eq!(second, base);
        let area = crate::session::tests::Area::new();
        with_test_data(&area.0, || assert_eq!(local_app_data().unwrap(), area.0));
        assert_eq!(local_app_data().unwrap(), base);
    }

    #[test]
    fn test_data_is_local_to_the_scope_even_on_unwind() {
        let area = crate::session::tests::Area::new();
        with_test_data(&area.0, || {
            let interrupted = std::panic::catch_unwind(|| {
                let nested = area.0.join("nested");
                with_test_data(&nested, || {
                    assert_eq!(local_app_data().unwrap(), nested);
                    panic!("interrupted test");
                });
            });
            assert!(interrupted.is_err());
            assert_eq!(local_app_data().unwrap(), area.0);
        });
        assert!(TEST_APP_DATA.with_borrow(Option::is_none));
    }

    #[test]
    fn final_names_preserve_native_units_and_never_use_a_stale_error_for_size() {
        let name = [b'a' as u16, 0xd800, b'z' as u16];
        let mut tries = 0;
        let got = read_final_name(|buf| {
            tries += 1;
            if tries == 1 {
                return buf.len() as u32;
            }
            assert!(buf.len() > 32 * 1024);
            buf[..name.len()].copy_from_slice(&name);
            name.len() as u32
        }).unwrap();
        assert_eq!(tries, 2);
        assert_eq!(got.as_os_str().encode_wide().collect::<Vec<_>>(), name);
        for length in [32 * 1024 + 8, u32::MAX] {
            let err = read_final_name(|_| length).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            assert!(err.raw_os_error().is_none());
        }
    }

    #[test]
    fn a_link_cannot_confirm_a_failed_shared_rename() {
        let area = crate::session::tests::Area::new();
        let file = area.0.join("file");
        let link = area.0.join("alias");
        std::fs::write(&file, b"unchanged").unwrap();
        assert!(matches!(holder(&file), Some(Some(_))));
        assert_eq!(holder(&link), Some(None));
        std::os::windows::fs::symlink_file(&file, &link).unwrap();
        assert_eq!(holder(&link), None);
        assert_eq!(std::fs::read(file).unwrap(), b"unchanged");
    }

    #[test]
    fn an_ordinary_save_stays_marked_through_the_staged_access_check() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("saved.txt");
        let update = snap(b"replacement".to_vec());
        for restricted in [false, true] {
            std::fs::write(&path, b"original").unwrap();
            let before = Stamp::of_path(&path).unwrap();
            let write = || {
                if restricted {
                    save_local(&update, &path, Some(before.into()), false)
                } else {
                    save(&update, &path, Some(before.into()), false)
                }
            };
            let _expected = scoped(&EXPECT_MARK, true);
            let keep = scoped(&KEEP_MARK, true);
            let refused = write();
            drop(keep);
            assert!(!EXPECT_MARK.replace(false), "missed the access check");
            assert!(matches!(refused, Err(SaveError::Io(e)) if e.to_string().contains("刪除標記")));
            assert_eq!(Stamp::of_path(&path).unwrap(), before);
            assert_eq!(std::fs::read(&path).unwrap(), b"original");
            assert_eq!(std::fs::read_dir(&area.0).unwrap().count(), 1);
            let _expected = scoped(&EXPECT_MARK, true);
            assert!(write().is_ok());
            assert!(!EXPECT_MARK.replace(false), "missed the access check");
            assert_eq!(std::fs::read(&path).unwrap(), b"replacement");
            assert_eq!(std::fs::read_dir(&area.0).unwrap().count(), 1);
        }
    }

    #[test]
    fn a_file_still_marked_for_deletion_is_not_passed_on() {
        let d = folder("still-marked");
        let path = d.join("pending");
        let mut o = OpenOptions::new();
        o.access_mode((FILE_GENERIC_WRITE | DELETE).0).write(true).create(true).truncate(true);
        let f = o.open(&path).unwrap();
        delete(&f).unwrap();
        let keep = scoped(&KEEP_MARK, true);
        let refused = spare(&f);
        drop(keep);
        assert!(refused.is_err());
        spare(&f).unwrap();
        drop(f);
        assert!(path.exists());
        std::fs::remove_dir_all(d).unwrap();
    }
    pub(super) fn try_writing(path: &Path) {
        if let Some(creation) = CHANGE_METADATA.take() {
            let before = std::fs::metadata(path).unwrap();
            let info = if creation {
                FILE_BASIC_INFO { CreationTime: before.creation_time() as i64 - 60_000_000, ..Default::default() }
            } else {
                let attrs = before.file_attributes() ^ FILE_ATTRIBUTE_NOT_CONTENT_INDEXED.0;
                FILE_BASIC_INFO { FileAttributes: attrs, ..Default::default() }
            };
            let file = OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0).open(path).unwrap();
            // SAFETY: this handle and the fixed-size buffer belong to the isolated fixture.
            unsafe {
                SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileBasicInfo, (&info as *const FILE_BASIC_INFO).cast(), std::mem::size_of_val(&info) as u32)
            }.unwrap();
        }
        if let Some(action) = CHANGE_STREAM.take() {
            let modified = std::fs::metadata(path).unwrap().modified().unwrap();
            match action {
                "rewrite" => std::fs::write(stream(path, "first"), b"late").unwrap(),
                "add" => std::fs::write(stream(path, "third"), b"added").unwrap(),
                "remove" => std::fs::remove_file(stream(path, "first")).unwrap(),
                _ => unreachable!(),
            }
            OpenOptions::new().access_mode(FILE_WRITE_ATTRIBUTES.0).open(path).unwrap().set_modified(modified).unwrap();
        }
        if let Some((link, other)) = REDIRECT.take() {
            std::fs::remove_file(&link).unwrap();
            std::os::windows::fs::symlink_file(other, link).unwrap();
        }
        if WRITABLE.get().is_some() {
            WRITABLE.set(Some(OpenOptions::new().write(true).open(path).is_ok()));
        }
    }
    /// Held by tests that look at or add to the private folders.
    static PRIVATE: Mutex<()> = Mutex::new(());

    fn folder(name: &str) -> PathBuf {
        let d = crate::session::tests::test_root().join(format!("fastedit-test-{name}-{}", unique()));
        std::fs::create_dir(&d).unwrap();
        d
    }
    fn text(c: char) -> Vec<u8> {
        c.to_string().repeat(3_000_000).into_bytes()
    }
    fn snap(b: Vec<u8>) -> Snapshot {
        Snapshot::from_source(Source::from_bytes(b, Enc::Utf8), Enc::Utf8)
    }
    fn wine() -> bool {
        unsafe {
            use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
            GetProcAddress(GetModuleHandleW(windows::core::w!("ntdll.dll")).unwrap(), windows::core::s!("wine_get_version")).is_some()
        }
    }
    fn list_files(d: &Path) -> io::Result<Vec<PathBuf>> {
        std::fs::read_dir(d)?.map(|item| item.map(|f| f.path())).collect()
    }
    fn files_in(d: &Path) -> Vec<PathBuf> {
        list_files(d).unwrap()
    }
    /// What this process has in a private folder under a name ending in `end`.
    fn private(kind: &str, end: &str) -> Vec<PathBuf> {
        let start = format!("{:x}-", std::process::id());
        let folder = data_dir().unwrap().join(kind);
        if !folder.try_exists().unwrap() {
            return Vec::new();
        }
        let mut v = files_in(&folder);
        v.retain(|p| p.file_name().is_some_and(|n| n.to_string_lossy().starts_with(&start) && n.to_string_lossy().ends_with(end)));
        v.sort();
        v
    }
    fn copy_of(b: &[u8], encrypted: bool) -> io::Result<Arc<Source>> {
        let src = Source::from_bytes(b.to_vec(), Enc::Utf8);
        local_copy(&src, Enc::Utf8, &AtomicBool::new(false), &|_| {}, Arc::new(|| {}), encrypted)
    }
    fn encrypted(p: &Path) -> bool {
        is_encrypted(&std::fs::metadata(p).unwrap())
    }

    #[test]
    fn nothing_is_written_when_encryption_is_ignored() {
        let _lock = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        let d = folder("ignored");
        let name = format!("ignored-{}.txt", std::process::id());
        let p = d.join(&name);
        std::fs::write(&p, "old").unwrap();
        let copies = private("copies", ".tmp");
        let ignored = scoped(&IGNORE_ENCRYPTION, true);
        let copy = copy_of(b"secret", true);
        let beside = save(&snap(b"secret".to_vec()), &p, None, true);
        let recovery = save_new(&snap(b"secret".to_vec()), &d.join("recovery.txt"), &Protection::new(true));
        let elsewhere = save(&snap(b"secret".to_vec()), &d.join("new.txt"), None, true);
        drop(ignored);
        // The reason must be this one, not some other failure.
        let why = "無法建立加密的檔案";
        assert!(copy.err().is_some_and(|e| e.to_string().contains(why)));
        // An existing plain file must be refused even before an encrypted
        // temporary file is attempted. New names still test creation itself.
        assert!(matches!(beside, Err(SaveError::Io(e)) if e.to_string().contains("目標檔案沒有加密")));
        for r in [recovery, elsewhere] {
            assert!(matches!(r, Err(SaveError::Io(e)) if e.to_string().contains(why)));
        }
        assert_eq!(std::fs::read(&p).unwrap(), b"old");
        assert_eq!(files_in(&d), [p]);
        assert_eq!(private("copies", ".tmp"), copies);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_missing_or_replaced_target_before_the_final_byte_comparison_is_a_conflict() {
        let previous = snap(b"original".to_vec());
        let current = snap(b"edited".to_vec());
        for local in [true, false] {
            for directory in [true, false] {
                for digest in [true, false] {
                    let area = crate::session::tests::Area::new();
                    let path = area.0.join("target");
                    std::fs::write(&path, b"original").unwrap();
                    let mut expected = FileVersion::capture(&path, local).unwrap().unwrap();
                    if !digest {
                        expected.digest = None;
                    }
                    let _move = scoped(&MOVE_ORIGINAL, Some(directory));
                    let result = save_checked(
                        &current, &path, expected, (!digest).then_some(&previous), &Protection::new(false),
                        SaveOptions { local_only: local, ..Default::default() },
                    );
                    assert_eq!(MOVE_ORIGINAL.take(), None);
                    match result {
                        Err(SaveError::Changed) => {}
                        Err(SaveError::Io(error) | SaveError::NoTemp(error) | SaveError::Unconfirmed(error, _)) => {
                            panic!("unexpected I/O error, local={local} directory={directory} digest={digest}: {error}");
                        }
                        _ => panic!("expected a conflict, local={local} directory={directory} digest={digest}"),
                    }
                    assert_eq!(path.try_exists().unwrap(), directory);
                    if directory {
                        assert!(path.is_dir() && files_in(&path).is_empty());
                    }
                    let moved = area.0.join("moved.original");
                    assert_eq!(Stamp::of_path(&moved).unwrap(), expected.stamp);
                    assert_eq!(std::fs::read(moved).unwrap(), b"original");
                    assert_eq!(files_in(&area.0).len(), 1 + usize::from(directory));
                    assert_eq!(current.read(0, current.len(), Access::Block).unwrap(), b"edited");
                }
            }
        }
    }

    #[test]
    fn an_unavailable_volume_never_counts_as_a_missing_original() {
        use interruption::{fail_at, Point::Inspect};
        let area = crate::session::tests::Area::new();
        let path = area.0.join("original");
        std::fs::write(&path, b"initial").unwrap();
        let stamp = Stamp::of_path(&path).unwrap();
        let snapshot = snap(b"changed".to_vec());
        for code in [21, 51, 53, 54, 55, 59, 64, 67, 121, 1167, 1203, 1222, 1231, 1232, 1256] {
            assert!(watchplan::unreachable(code));
            let probe = fail_at(Inspect, code, || must_encrypt(Some(stamp), Some(&path), false));
            assert_eq!(probe.unwrap_err().raw_os_error(), Some(code));
            let capture = fail_at(Inspect, code, || FileVersion::capture(&path, false));
            assert_eq!(capture.unwrap_err().raw_os_error(), Some(code));
            for restricted in [false, true] {
                let outcome = fail_at(Inspect, code, || {
                    let options = SaveOptions { local_only: restricted, ..Default::default() };
                    save_checked(&snapshot, &path, stamp.into(), None, &Protection::new(false), options)
                });
                assert!(matches!(outcome, Err(SaveError::Io(e)) if e.raw_os_error() == Some(code)));
            }
        }
        assert_eq!(Stamp::of_path(&path).unwrap(), stamp);
        assert_eq!(std::fs::read(&path).unwrap(), b"initial");
        assert_eq!(files_in(&area.0), [path]);
    }

    #[test]
    fn a_replacement_must_preserve_storage_and_cloud_policies() {
        for tag in [FILE_ATTRIBUTE_COMPRESSED, FILE_ATTRIBUTE_SPARSE_FILE, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_UNPINNED] {
            let flags = tag.0 | FILE_ATTRIBUTE_ARCHIVE.0;
            assert!(require_storage(flags, tag.0).is_ok());
            assert!(require_storage(flags, 0).unwrap_err().to_string().contains("另存"));
            assert!(require_storage(0, flags).is_err());
        }
        assert!(require_storage(FILE_ATTRIBUTE_HIDDEN.0, FILE_ATTRIBUTE_SYSTEM.0).is_ok());
    }

    #[test]
    fn losing_the_file_id_is_not_a_request_for_overwrite_consent() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("destination");
        std::fs::write(&path, b"original").unwrap();
        let version = FileVersion::capture(&path, false).unwrap().unwrap();
        let _missing = scoped(&MISSING_ID, true);
        let result = save(&snap(b"other".to_vec()), &path, Some(version), false);
        assert!(matches!(result, Err(SaveError::Io(e)) if e.to_string().contains("識別碼")));
        assert!(!MISSING_ID.get());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(files_in(&area.0), [path]);
    }

    #[test]
    fn a_file_without_delete_access_reports_the_native_error() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("not-deletable");
        std::fs::write(&path, b"kept").unwrap();
        let f = File::open(&path).unwrap();
        assert_eq!(delete(&f).unwrap_err().raw_os_error(), Some(5));
        assert_eq!(std::fs::read(&path).unwrap(), b"kept");
    }

    #[test]
    fn the_original_stays_closed_to_writers_through_the_final_identity_check() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("writing");
        for local in [false, true] {
            std::fs::write(&path, b"old").unwrap();
            let before = FileVersion::capture(&path, local).unwrap().unwrap();
            let _test = scoped(&EXPECT_WRITER_DENIED, true);
            let save_it = if local { save_local } else { save };
            assert!(save_it(&snap(b"new".to_vec()), &path, Some(before), false).is_ok());
            assert!(!EXPECT_WRITER_DENIED.get());
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            OpenOptions::new().write(true).open(&path).unwrap();
        }
    }

    #[test]
    fn cancelling_destination_capture_between_blocks_never_offers_a_partial_digest() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("capture");
        let bytes = vec![b'F'; (2 << 20) + 5];
        std::fs::write(&path, &bytes).unwrap();
        for local in [false, true] {
            let cancel = AtomicBool::new(false);
            {
                let _stop = scoped(&CANCEL_HASH, true);
                let result = FileVersion::capture_for(&path, local, &cancel);
                assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
                assert!(cancel.load(Ordering::Relaxed));
            }
            assert!(FileVersion::capture_for(&area.0.join("absent"), local, &cancel)
                .is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            cancel.store(false, Ordering::Relaxed);
            let retry = FileVersion::capture_for(&path, local, &cancel).unwrap().unwrap();
            assert!(retry.digest.is_some() && retry.matches_original(&path, local, &cancel).unwrap());
        }
        assert_eq!(std::fs::read(path).unwrap(), bytes);
    }

    #[test]
    fn a_replaced_file_is_still_open_under_its_current_name_and_alias() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("open");
        let alias = area.0.join("alias");
        let moved = area.0.join("moved");
        std::fs::write(&path, b"first").unwrap();
        let held = [(Stamp::of_path(&path).unwrap(), Probe::new(&path, false))];
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, b"later").unwrap();
        std::fs::hard_link(&path, &alias).unwrap();
        assert!(!held[0].0.identity_hint(&Stamp::of_path(&alias).unwrap()));
        assert_eq!(open_elsewhere(&path, &held, vec![]), Elsewhere::Yes);
        assert_eq!(open_elsewhere(&alias, &held, vec![]), Elsewhere::Yes);
        assert_eq!(open_elsewhere(&moved, &held, vec![]), Elsewhere::No);
        assert_eq!(std::fs::read(path).unwrap(), b"later");
        assert_eq!(std::fs::read(moved).unwrap(), b"first");
    }

    #[test]
    fn a_target_probe_must_answer_before_aliases_can_be_excluded() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("held");
        std::fs::write(&path, b"held").unwrap();
        let held = [(Stamp::of_path(&path).unwrap(), Probe::new(&path, false))];
        for code in [5, 53, 64] {
            let found = open_elsewhere_with(&path, &held, vec![], Instant::now() + IDENTIFY, move |_| {
                Err(io::Error::from_raw_os_error(code))
            });
            assert_eq!(found, Elsewhere::Unsure);
        }
        let incomplete = Stamp { id: (0, 0), identity: None, ..held[0].0 };
        assert_eq!(open_elsewhere_with(&path, &held, vec![], Instant::now() + IDENTIFY, move |_| Ok(incomplete)), Elsewhere::Unsure);
        assert_eq!(open_elsewhere_with(&path, &held, vec![], Instant::now(), Stamp::peek), Elsewhere::NoAnswer);
        let (send, wait) = std::sync::mpsc::channel::<()>();
        let found = open_elsewhere_with(&path, &held, vec![], Instant::now() + Duration::from_millis(40), move |p| {
            let _ = wait.recv_timeout(IDENTIFY);
            Stamp::peek(p)
        });
        drop(send);
        assert_eq!(found, Elsewhere::NoAnswer);
        assert_eq!(open_elsewhere(&area.0.join("missing"), &held, vec![]), Elsewhere::No);
        assert_eq!(open_elsewhere(&path, &held, vec![]), Elsewhere::Yes);
        assert_eq!(std::fs::read(path).unwrap(), b"held");
    }

    #[test]
    fn an_open_replaced_before_scanning_cannot_publish_a_full_buffer() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("replaced-before-scan");
        let bytes = b"same head\n";
        std::fs::write(&path, bytes).unwrap();
        let original = open(&path, Arc::new(|| {})).unwrap();
        std::fs::rename(&path, area.0.join("original")).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert!(matches!(scan(&original, &AtomicBool::new(false), &|_| {}), Scan::Failed));
        assert!(!original.source.in_memory());
        assert!(original.source.index().is_none());
        assert_eq!(&*original.source.chunk(0, Access::Cached).unwrap(), bytes);
        let new = open(&path, Arc::new(|| {})).unwrap();
        assert!(matches!(scan(&new, &AtomicBool::new(false), &|_| {}), Scan::Done { .. }));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }

    #[test]
    fn an_unreadable_second_encoding_sample_fails_the_scan() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("ambiguous");
        let mut input = vec![b'a'; PAGE];
        input.extend([0xff, b'\n']);
        std::fs::write(&path, &input).unwrap();
        let opened = open(&path, Arc::new(|| {})).unwrap();
        assert!(opened.guess && opened.enc == Enc::Utf8);
        let result = interruption::fail_at(interruption::Point::ScanSample, 64, || {
            scan(&opened, &AtomicBool::new(false), &|_| {})
        });
        assert!(matches!(result, Scan::Failed));
        assert_eq!(std::fs::read(&path).unwrap(), input);
        let reopened = open(&path, Arc::new(|| {})).unwrap();
        assert!(matches!(scan(&reopened, &AtomicBool::new(false), &|_| {}), Scan::Done { .. }));
    }

    #[test]
    fn a_stalled_share_cannot_hide_a_local_alias_in_the_loading_list() {
        use std::sync::mpsc;
        let share = Probe::new(Path::new(r"\\slow.invalid\share\a"), false);
        let local = Probe::new(Path::new(r"C:\pending.txt"), true);
        let target = Probe::new(Path::new(r"C:\saved.txt"), false);
        let (release, stalled) = mpsc::channel::<()>();
        let answers = compare_probes(target, vec![share, local.clone()], Instant::now() + IDENTIFY, move |_, other| {
            if other == &local {
                Some(true)
            } else {
                let _ = stalled.recv_timeout(IDENTIFY + Duration::from_secs(5));
                None
            }
        }).unwrap();
        drop(release);
        assert_eq!(answers, [None, Some(Some(true))]);
    }

    #[test]
    fn no_identity_worker_cannot_authorize_an_overwrite_of_a_pending_file() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("held");
        std::fs::write(&path, b"held").unwrap();
        let probe = Probe::new(&path, false);
        crate::resources::starved(|| {
            assert_eq!(open_elsewhere(&path, &[], vec![probe.clone()]), Elsewhere::NoAnswer);
            assert_eq!(which_are(probe.clone(), vec![probe.clone()]), [None]);
        });
    }

    #[test]
    fn an_empty_save_and_a_later_capture_agree_on_the_digest() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("empty");
        let Ok(written) = save(&snap(Vec::new()), &path, None, false) else { panic!("empty save failed") };
        let observed = FileVersion::capture(&path, false).unwrap().unwrap();
        assert_eq!(written.digest, Some(crate::memory::sha256(b"").unwrap()));
        assert_eq!(written.digest, observed.digest);
        assert_eq!(written.stamp, observed.stamp);
        assert!(std::fs::read(&path).unwrap().is_empty());
    }

    #[test]
    fn a_missing_file_keeps_what_was_seen_when_opened() {
        let gone = folder("gone").join("gone.txt");
        for encrypted in [true, false] {
            let opened = Stamp { len: 0, modified: 0, id: (0, 0), identity: None, encrypted };
            assert_eq!(must_encrypt(Some(opened), Some(&gone), false).unwrap(), encrypted);
        }
        let _ = std::fs::remove_dir_all(gone.parent().unwrap());
    }

    #[test]
    fn an_encrypted_file_stays_encrypted() {
        let _lock = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        let d = folder("efs");
        let name = format!("efs-{}.txt", std::process::id());
        let p = d.join(&name);
        std::fs::write(&p, "old").unwrap();
        let plain = Stamp::of_path(&p).unwrap();
        // Written straight to stderr, so it shows even when the test passes.
        let say = |s: String| writeln!(io::stderr(), "{s}").unwrap();
        if let Err(e) = unsafe { EncryptFileW(PCWSTR(wide(&p).as_ptr())) } {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "EFS fixture required in CI: {e}");
            say(format!("EFS not available: {e}"));
            let _ = std::fs::remove_dir_all(&d);
            return;
        }
        // Wine claims success without doing anything.
        if wine() && !encrypted(&p) {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "Windows EFS required in CI");
            say("EFS not available: Wine".into());
            let _ = std::fs::remove_dir_all(&d);
            return;
        }
        say("EFS available".into());
        let was = open(&p, Arc::new(|| {})).unwrap().stamp;
        assert!(was.encrypted);
        // Encrypted after it was opened.
        assert!(!plain.encrypted && must_encrypt(Some(plain), Some(&p), false).unwrap());

        let before = private("copies", ".tmp");
        let copy = copy_of(b"secret", true).unwrap();
        let mut new = private("copies", ".tmp");
        new.retain(|f| !before.contains(f));
        assert_eq!(new.len(), 1);
        assert!(encrypted(&new[0]));
        drop(copy);

        let grants = efs::Grants::read(&p).unwrap();
        efs::tests::check_swapped_file(&grants, &p, was);
        // Mismatches on either side, before data or just before replacement.
        // The latter cases use force and still must keep the original.
        for query in 2..=5 {
            let _change = efs::tests::change_at(query);
            let result = save(&snap(b"should not replace".to_vec()), &p, (query < 4).then_some(was.into()), true);
            let why = match result {
                Err(SaveError::Io(e)) => e.to_string(),
                Err(SaveError::NoTemp(e)) => panic!("EFS query {query}, cannot prepare: {e}"),
                _ => panic!("EFS query {query}, expected a grant mismatch"),
            };
            assert!(why.contains("EFS") && efs::tests::was_observed(), "EFS query {query}: {why}");
            assert_eq!(Stamp::of_path(&p).unwrap(), was);
            assert_eq!(std::fs::read(&p).unwrap(), b"old");
            assert_eq!(files_in(&d), std::slice::from_ref(&p));
            assert!(grants == efs::Grants::read(&p).unwrap());
        }

        // Without `keep_encrypted` the target's own attribute decides.
        for (content, checked, keep) in [("one", true, false), ("two", false, false), ("beside", true, true), ("in place", false, true)] {
            let now = Stamp::of_path(&p).unwrap();
            let written = save(&snap(content.into()), &p, checked.then_some(now.into()), keep).unwrap_or_else(|e| {
                if let SaveError::Io(why) = e {
                    panic!("EFS replacement failed: {why}");
                }
                panic!("EFS replacement failed");
            });
            assert!(grants == efs::Grants::read(&p).unwrap());
            assert_eq!(written.stamp, Stamp::of_path(&p).unwrap());
            assert_eq!(written.digest, Some(crate::memory::sha256(content.as_bytes()).unwrap()));
            assert_ne!(now.id, written.stamp.id);
            assert_eq!(std::fs::read(&p).unwrap(), content.as_bytes());
            assert!(encrypted(&p), "{content}");
        }

        let mark = d.join(format!("{name}:mark"));
        std::fs::write(&mark, "stream").unwrap();
        save(&snap(b"in place".to_vec()), &p, None, false).ok().unwrap();
        assert_eq!(std::fs::read(&mark).unwrap(), b"stream");
        assert!(encrypted(&p));

        // A restricted save, which keeps the name on the file while it asks about it.
        let now = Stamp::of_path(&p).unwrap();
        let written = save_local(&snap(b"in place".to_vec()), &p, Some(now.into()), true).ok().unwrap();
        assert_ne!(now.id, written.stamp.id);
        assert!(grants == efs::Grants::read(&p).unwrap());
        assert_eq!(std::fs::read(&p).unwrap(), b"in place");
        assert_eq!(std::fs::read(&mark).unwrap(), b"stream");
        assert!(encrypted(&p));

        let other = d.join("new.txt");
        save_new(&snap(b"elsewhere".to_vec()), &other, &Protection::new(true)).ok().unwrap();
        assert_eq!(std::fs::read(&other).unwrap(), b"elsewhere");
        assert!(encrypted(&other));

        // Writing into a file that is not encrypted must not happen.
        let bare_name = format!("bare-{}.txt", std::process::id());
        let bare = d.join(&bare_name);
        std::fs::write(&bare, "bare").unwrap();
        let refused = save(&snap(b"secret".to_vec()), &bare, None, true);
        assert!(matches!(refused, Err(SaveError::Io(e)) if e.to_string().contains("目標檔案沒有加密")));
        assert_eq!(std::fs::read(&bare).unwrap(), b"bare");
        let safe = d.join("protected-copy.txt");
        save_new(&snap(b"secret".to_vec()), &safe, &Protection::new(true)).ok().unwrap();
        assert!(encrypted(&safe));
        assert_eq!(std::fs::read(&safe).unwrap(), b"secret");

        // A blocked replacement may not fall back to an in-place write.
        // Only a separately requested, encrypted copy is left behind.
        let hold = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).open(&p).unwrap();
        let failed = save(&snap(b"kept".to_vec()), &p, None, true);
        drop(hold);
        assert!(matches!(failed, Err(SaveError::Io(_))));
        let kept = d.join("kept.txt");
        save_new(&snap(b"kept".to_vec()), &kept, &Protection::new(true)).ok().unwrap();
        assert!(encrypted(&kept));
        assert_eq!(std::fs::read(&kept).unwrap(), b"kept");
        assert!(encrypted(&p));
        assert_eq!(std::fs::read(&p).unwrap(), b"in place");
        assert_eq!(std::fs::read(&mark).unwrap(), b"stream");

        // Saving by force after the original was deleted.
        std::fs::remove_file(&p).unwrap();
        save(&snap(b"again".to_vec()), &p, None, true).ok().unwrap();
        assert!(encrypted(&p));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Tidying runs while the program is in use, so it must pass by every copy in use.
    #[test]
    fn tidying_never_removes_a_copy_in_use() {
        let _lock = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        let area = crate::session::tests::Area::new();
        with_test_data(&area.0, || tidy_while_copying(&area.0));
    }

    fn tidy_while_copying(base: &Path) {
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Relaxed);
            }
        }
        let dir = data_dir().unwrap().join("copies");
        std::fs::create_dir_all(&dir).unwrap();
        let before = private("copies", ".tmp");
        let stale = dir.join(copy_name());
        std::fs::write(&stale, "left by a crash").unwrap();
        let body = b"still in use\n".repeat(10_000);
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                while !done.load(Ordering::Relaxed) {
                    tidy_copies(base);
                }
            });
            // Also stops the other thread when an assertion fails.
            let _stop = Stop(&done);
            let mut held = vec![];
            for n in 1..=30 {
                held.push(copy_of(&body, false).unwrap());
                let mut now = private("copies", ".tmp");
                now.retain(|p| *p != stale && !before.contains(p));
                assert_eq!(now.len(), n);
                // Read back from disk, not from what may still be in memory.
                for p in now {
                    let mut got = vec![];
                    open_shared(&p).unwrap().read_to_end(&mut got).unwrap();
                    assert!(got == body, "{}", p.display());
                }
            }
        });
        tidy_copies(base);
        assert!(!stale.exists());
    }

    pub(crate) fn junction(link: &Path, target: &Path) {
        let o = Command::new("cmd").args(["/c", "mklink", "/J"]).arg(link).arg(target).output().unwrap();
        assert!(o.status.success(), "mklink: {}", String::from_utf8_lossy(&o.stderr));
    }
    /// An empty stand-in for LocalAppData.
    fn base(name: &str) -> PathBuf {
        folder(name)
    }

    #[test]
    fn only_names_of_copies_are_recognised() {
        assert!(is_copy_name(&copy_name()) && is_copy_name("0-a-f.tmp"));
        assert!(is_copy_name("ffffffff-ffffffffffffffff-ffffffffffffffff.tmp"));
        for name in ["01-a-f.tmp", "1-0a-f.tmp", "1-a-00.tmp", "100000000-a-f.tmp", "1-10000000000000000-f.tmp", "1-a-10000000000000000.tmp"] {
            assert!(!is_copy_name(name), "{name}");
        }
        for other in ["a.tmp", "1-2.tmp", "1-2-3-4.tmp", "1--3.tmp", "-2-3.tmp", "1-2-.tmp", "1-2-g.tmp", "A-2-3.tmp", "1-2-3.TMP", "1-2-3.tmp.txt", "1-2-3"] {
            assert!(!is_copy_name(other), "{other}");
        }
    }

    #[test]
    fn tidying_removes_only_what_is_certainly_ours() {
        let b = base("tidy");
        let copies = b.join("FastEdit").join("copies");
        let outside = b.join("outside");
        std::fs::create_dir_all(&copies).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let stale = copies.join(copy_name());
        std::fs::write(&stale, "left by a crash").unwrap();
        let protected = copies.join(copy_name());
        std::fs::write(&protected, "left by a crash").unwrap();
        // Where there is no EFS this is just another leftover.
        let _ = unsafe { EncryptFileW(PCWSTR(wide(&protected).as_ptr())) };
        let foreign = copies.join("notes.tmp");
        std::fs::write(&foreign, "not ours").unwrap();
        let lookalike = copies.join("feedc0ffeed-1-2.tmp");
        std::fs::write(&lookalike, "keep").unwrap();
        let sub = copies.join(copy_name());
        std::fs::create_dir(&sub).unwrap();
        let link = copies.join(copy_name());
        junction(&link, &outside);
        let original = outside.join("original");
        std::fs::write(&original, "other name").unwrap();
        let hard = copies.join(copy_name());
        std::fs::hard_link(&original, &hard).unwrap();
        tidy_copies(&b);
        assert!(!stale.exists() && !protected.exists() && !hard.exists());
        assert_eq!(std::fs::read(&lookalike).unwrap(), b"keep");
        assert_eq!(std::fs::read(&original).unwrap(), b"other name");
        assert!(foreign.exists() && sub.is_dir() && std::fs::symlink_metadata(&link).is_ok() && outside.is_dir());
        let _ = std::fs::remove_dir_all(&b);
    }

    #[test]
    fn cleanup_pins_both_directories_and_never_creates_a_missing_one() {
        let b = base("tidy-pinned");
        let root = b.join("FastEdit");
        tidy_copies(&b);
        assert!(!root.exists());
        let copies = root.join("copies");
        std::fs::create_dir_all(&copies).unwrap();
        let guard = store::PrivateFolder::open(&b, "copies", false).unwrap();
        for path in [&copies, &root] {
            assert!(std::fs::rename(path, b.join("moved")).is_err());
        }
        drop(guard);
        std::fs::rename(&copies, b.join("moved")).unwrap();
        std::fs::remove_dir_all(&b).unwrap();
    }

    /// A link in place of either folder: nothing behind it is removed or written.
    #[test]
    fn a_linked_private_folder_is_left_alone() {
        for level in ["copies", "FastEdit"] {
            let b = base(&format!("linked-{level}"));
            let target = b.join("target");
            let (link, behind) = match level {
                "copies" => (b.join("FastEdit").join("copies"), target.clone()),
                _ => (b.join("FastEdit"), target.join("copies")),
            };
            std::fs::create_dir_all(&behind).unwrap();
            std::fs::create_dir_all(link.parent().unwrap()).unwrap();
            junction(&link, &target);
            assert!(store::PrivateFolder::open(&b, "copies", false).is_err());
            let theirs = behind.join(copy_name());
            std::fs::write(&theirs, "theirs").unwrap();
            tidy_copies(&b);
            assert_eq!(std::fs::read(&theirs).unwrap(), b"theirs", "{level}");
            let mut o = OpenOptions::new();
            o.read(true).write(true).create_new(true).custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0);
            let made = create_private(&b, "copies", &copy_name(), &mut o, false);
            assert!(made.is_err_and(|e| e.to_string().contains("別的位置")), "{level}");
            assert_eq!(files_in(&behind), [theirs], "{level}");
            let _ = std::fs::remove_dir_all(&b);
        }
        // The same without delete-on-close.
        let b = base("linked-plain");
        let target = b.join("target");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::create_dir_all(b.join("FastEdit")).unwrap();
        junction(&b.join("FastEdit").join("copies"), &target);
        let mut o = OpenOptions::new();
        o.access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0).write(true).create_new(true);
        assert!(create_private(&b, "copies", "1-2-3-a.txt", &mut o, false).is_err());
        assert!(files_in(&target).is_empty());
        let _ = std::fs::remove_dir_all(&b);
    }

    /// The folder above the private ones may be redirected by the system or an administrator.
    #[test]
    fn a_redirected_base_still_works() {
        let b = base("redirected");
        let target = b.join("target");
        std::fs::create_dir_all(&target).unwrap();
        let via = b.join("via");
        junction(&via, &target);
        let mut o = OpenOptions::new();
        o.access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | DELETE).0).write(true).create_new(true);
        let (f, path) = create_private(&via, "copies", &copy_name(), &mut o, false).unwrap();
        drop(f);
        assert!(path.exists());
        tidy_copies(&via);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(&b);
    }

    fn same_file(a: &Path, b: &Path) -> Option<bool> {
        Probe::new(a, false).same_file(&Probe::new(b, false))
    }

    #[test]
    fn invalid_utf16_is_not_the_replacement_character_or_another_surrogate() {
        let raw = |unit| {
            let mut name: Vec<_> = r"\Device\HarddiskVolume2\".encode_utf16().collect();
            name.push(unit);
            PathBuf::from(std::ffi::OsString::from_wide(&name))
        };
        let a = raw(0xd800);
        let b = raw(0xd801);
        assert_eq!(a.to_string_lossy(), b.to_string_lossy());
        assert_ne!(name_key(&a), name_key(&b));
        assert_ne!(name_key(&a), name_key(&raw(0xfffd)));
        assert_eq!(name_key(&a), name_key(&a));
        assert_eq!(name_key(Path::new(r"\\?\C:\A")), name_key(Path::new("c:/a")));
        for by_id in [None, Some(true)] {
            assert_eq!(compare_locations(by_id, &a, &b), None);
        }
        assert_eq!(compare_locations(Some(false), &a, &b), Some(false));
    }

    #[test]
    fn reconnecting_requires_a_strong_id_and_the_same_location_and_protection() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("source");
        std::fs::write(&path, b"abcd").unwrap();
        let first = open_regular(&path).unwrap();
        let stamp = Stamp::of(&first).unwrap();
        let device = real_path(&first).unwrap();
        let again = open_regular(&path).unwrap();
        assert!(reconnects(stamp, &device, &again));
        assert!(!reconnects(Stamp { identity: None, ..stamp }, &device, &again));
        assert!(!reconnects(Stamp { encrypted: !stamp.encrypted, ..stamp }, &device, &again));
        assert!(!reconnects(stamp, Path::new(r"\Device\MissingVolume\source"), &again));
        std::fs::rename(&path, area.0.join("held")).unwrap();
        let other = File::create(&path).unwrap();
        other.set_len(stamp.len).unwrap();
        other.set_modified(first.metadata().unwrap().modified().unwrap()).unwrap();
        drop(other);
        let other = open_regular(&path).unwrap();
        assert!(!reconnects(stamp, &device, &other));
        for id in [(0, 1), (u32::MAX, 1), (3, 0), (3, u64::MAX)] {
            assert!(!usable_index(id));
        }
        assert!(usable_index((3, 1)));
    }

    #[test]
    fn identity_checks_respect_both_paths_even_while_opening_or_saving_as() {
        let area = crate::session::tests::Area::new();
        let dir = area.0.join("original");
        let link = area.0.join("redirect");
        std::fs::create_dir(&dir).unwrap();
        let real = dir.join("sample.txt");
        std::fs::write(&real, b"sample").unwrap();
        junction(&link, &dir);
        let alias = link.join("sample.txt");
        let stamp = Stamp::of_path(&real).unwrap();
        let fixed = Probe::new(&real, true);
        let local = Probe::new(&alias, true);
        let ordinary = Probe::new(&alias, false);
        assert_eq!(which_are(fixed.clone(), vec![local.clone(), ordinary.clone()]), [None, Some(true)]);
        assert_eq!(which_are(local.clone(), vec![fixed.clone()]), [None]);
        assert_eq!(which_are(ordinary.clone(), vec![fixed]), [Some(true)]);
        assert_eq!(open_elsewhere(&real, &[(stamp, local.clone())], vec![]), Elsewhere::Unsure);
        assert_eq!(open_elsewhere(&real, &[], vec![local]), Elsewhere::No);
        assert_eq!(open_elsewhere(&real, &[], vec![ordinary]), Elsewhere::Yes);
        assert_eq!(std::fs::read(&real).unwrap(), b"sample");
        std::fs::remove_dir(link).unwrap();
    }

    #[test]
    fn a_long_identity_can_suggest_an_alias_without_a_legacy_index() {
        let stamp = Stamp {
            id: (0, 0),
            identity: Some((7, [9; 16])),
            len: 4,
            modified: 1,
            encrypted: false,
        };
        assert!(stamp.identity_hint(&Stamp {
            modified: 2,
            ..stamp
        }));
        assert!(!stamp.identity_hint(&Stamp {
            identity: Some((8, [9; 16])),
            ..stamp
        }));
        assert!(!stamp.identity_hint(&Stamp {
            identity: Some((7, [8; 16])),
            ..stamp
        }));
        for identity in [
            None,
            Some((0, [9; 16])),
            Some((u64::MAX, [9; 16])),
            Some((7, [0; 16])),
            Some((7, [255; 16])),
        ] {
            let unknown = Stamp { identity, ..stamp };
            assert!(!unknown.identity_hint(&unknown));
        }
        for id in [(0, 1), (u32::MAX, 1), (3, 0), (3, u64::MAX)] {
            let unknown = Stamp { id, identity: None, ..stamp };
            assert!(!unknown.identity_hint(&unknown));
            let known = Stamp { id, ..stamp };
            assert!(known.identity_hint(&known));
        }
    }

    #[test]
    fn another_name_for_an_open_file_is_recognised_before_writing() {
        let probe = |p: &Path| Probe::new(p, false);
        let d = folder("elsewhere");
        let (a, link, other, new) = (d.join("a.txt"), d.join("link.txt"), d.join("other.txt"), d.join("new.txt"));
        let _ = std::fs::remove_file(&link);
        std::fs::write(&a, "a").unwrap();
        std::fs::write(&other, "b").unwrap();
        std::fs::hard_link(&a, &link).unwrap();
        let held = [(Stamp::of_path(&a).unwrap(), probe(&a))];
        assert_eq!(open_elsewhere(&link, &held, vec![]), Elsewhere::Yes);
        assert_eq!(open_elsewhere(&link, &[], vec![probe(&d.join("missing")), probe(&a)]), Elsewhere::Yes);
        assert_eq!(open_elsewhere(&other, &held, vec![probe(&a)]), Elsewhere::No);
        assert_eq!(open_elsewhere(&new, &held, vec![probe(&a)]), Elsewhere::No);
        let legacy = [(
            Stamp {
                identity: None,
                ..held[0].0
            },
            probe(&a),
        )];
        assert_eq!(open_elsewhere(&link, &legacy, vec![]), Elsewhere::Yes);
        let long = Stamp {
            id: (0, 0),
            ..held[0].0
        };
        assert!(long.identity.is_some());
        assert_eq!(
            open_elsewhere(&link, &[(long, probe(&a))], vec![]),
            Elsewhere::Yes
        );
        // A stale hint alone must not classify a different file as the same.
        assert_eq!(
            open_elsewhere(&link, &[(long, probe(&other))], vec![]),
            Elsewhere::No
        );
        // No historical hint. The two live handles can still prove an alias.
        let unknown = [(
            Stamp {
                identity: None,
                ..long
            },
            probe(&a),
        )];
        assert!(!unknown[0].0.identity_hint(&held[0].0));
        assert_eq!(open_elsewhere(&link, &unknown, vec![]), Elsewhere::Yes);
        // The identity matches but the files differ, as when FAT gives a new file the
        // identity of a deleted one, or two file systems happen to agree.
        let collided = Stamp::of_path(&other).unwrap();
        assert_eq!(open_elsewhere(&other, &[(collided, probe(&a))], vec![]), Elsewhere::No);
        assert_eq!(open_elsewhere(&other, &[(collided, probe(&d.join("deleted")))], vec![]), Elsewhere::No);
        assert_eq!(same_file(&a, &link), Some(true));
        assert_eq!(same_file(&a, &other), Some(false));
        assert_eq!(same_file(&a, &d.join("deleted")), Some(false));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn asking_about_a_file_gets_in_nobodys_way() {
        let d = folder("asking");
        let p = d.join("a.txt");
        std::fs::write(&p, "one").unwrap();
        // Another program lets nobody else read, write or delete it.
        let held = OpenOptions::new().read(true).write(true).share_mode(0).open(&p).unwrap();
        if !wine() {
            assert!(Stamp::of_path(&p).is_err());
        }
        assert_eq!(Stamp::peek(&p).unwrap().len, 3);
        assert_eq!(same_file(&p, &p), Some(true));
        drop(held);
        assert!(Stamp::peek(&d).is_err() && Stamp::peek(Path::new(r"\\.\NUL")).is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn private_folders_are_closed_to_others() {
        let _lock = PRIVATE.lock().unwrap_or_else(|e| e.into_inner());
        let real = !wine();
        for kind in ["copies"] {
            let dir = data_dir().unwrap().join(kind);
            std::fs::create_dir_all(&dir).unwrap();
            let file = dir.join(format!("{}-access-test.tmp", unique()));
            std::fs::write(&file, "x").unwrap();
            let lists = [access_list(&dir), access_list(&file)];
            std::fs::remove_file(&file).unwrap();
            for (what, list) in ["folder", "file"].iter().zip(lists) {
                let list = list.unwrap();
                if !real {
                    continue;
                }
                // No list at all would let everyone in.
                assert!(list.contains('('), "{kind} {what}: missing access list");
                for ace in list.split('(').skip(1) {
                    let field: Vec<&str> = ace.trim_end_matches(')').split(';').collect();
                    let allows = ["A", "OA", "XA", "ZA"].contains(&field[0]);
                    assert!(!allows || !["WD", "BU", "AU", "AN", "BG", "IU"].contains(&field[5]), "{kind} {what}: unexpected access");
                }
            }
        }
    }

    const VICTIM: [&str; 3] = ["--exact", "files::tests::save_forever", "--test-threads=1"];

    /// Not a test by itself: the process that gets killed below.
    #[test]
    fn save_forever() {
        let Some(name) = std::env::var_os("FASTEDIT_VICTIM") else { return };
        assert!(std::env::args_os().skip(1).eq(VICTIM));
        let suffix = name.to_str().unwrap().strip_prefix("fe-session-").unwrap();
        assert!(!suffix.is_empty() && suffix.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'));
        let area = crate::session::tests::test_root().join(name);
        let round: u64 = std::env::var("FASTEDIT_VICTIM_ROUND").unwrap().parse().unwrap();
        let p = area.join("files").join("target.txt");
        with_test_data(&area, || {
            let mut c = if std::fs::read(&p).unwrap() == text('A') { 'B' } else { 'A' };
            let write = |value| {
                if save(&snap(text(value)), &p, None, false).is_err() {
                    panic!("test writer could not save in round {round}");
                }
            };
            write(c);
            assert!(std::fs::read(&p).unwrap() == text(c));
            File::create_new(area.join(format!("ready-{round}"))).unwrap();
            loop {
                c = if c == 'A' { 'B' } else { 'A' };
                write(c);
            }
        });
    }

    #[test]
    fn a_killed_save_leaves_a_whole_file() {
        let area = crate::session::tests::Area::new();
        let d = area.0.join("files");
        std::fs::create_dir(&d).unwrap();
        let p = d.join("target.txt");
        std::fs::write(&p, text('A')).unwrap();
        let mut seen = [0, 0];
        let mut left = 0;
        let mut empty = 0;
        for i in 0..60u64 {
            let ready = area.0.join(format!("ready-{i}"));
            let mut c = Command::new(std::env::current_exe().unwrap())
                .args(VICTIM)
                .env("FASTEDIT_VICTIM", area.0.file_name().unwrap())
                .env("FASTEDIT_VICTIM_ROUND", i.to_string())
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            // A process that never opened or published the file is not
            // evidence that its interruption preserved the document.
            let start = Instant::now();
            while !ready.exists() {
                if let Some(status) = c.try_wait().unwrap() {
                    panic!("round {i}: writer exited before confirmation ({status})");
                }
                if start.elapsed() >= Duration::from_secs(20) {
                    c.kill().unwrap();
                    let _ = c.wait().unwrap();
                    panic!("round {i}: no completed save");
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            std::thread::sleep(Duration::from_millis(40 + i * 7 % 90));
            assert!(c.try_wait().unwrap().is_none(), "round {i}: writer stopped");
            c.kill().unwrap();
            assert!(!c.wait().unwrap().success(), "round {i}: writer exited normally");
            let now = std::fs::read(&p).expect("the file must always exist");
            assert!(now == text('A') || now == text('B'), "round {i}: {} bytes", now.len());
            seen[(now[0] == b'B') as usize] += 1;
            // A writer killed while writing leaves no partial content. An empty
            // file can survive the instant between creating it and marking it
            // for deletion, a complete one the gap before the rename.
            for other in files_in(&d).into_iter().filter(|f| *f != p) {
                let rest = std::fs::read(&other).unwrap();
                if rest.is_empty() {
                    std::fs::remove_file(other).unwrap();
                    empty += 1;
                    continue;
                }
                assert!(rest == text('A') || rest == text('B'), "round {i}: {} bytes left behind", rest.len());
                std::fs::remove_file(other).unwrap();
                left += 1;
            }
        }
        assert!(left <= 2, "{left} temporary files left behind");
        println!("ended with A, B: {seen:?}; empty files left: {empty}");
    }

    #[test]
    fn a_save_that_cannot_read_its_source_changes_nothing() {
        let d = folder("source");
        let (p, q) = (d.join("source.txt"), d.join("target.txt"));
        std::fs::write(&p, text('S')).unwrap();
        std::fs::write(&q, "old").unwrap();
        let s = Source::from_file(&p, open_shared(&p).unwrap(), 3_000_000, Arc::new(|| {}));
        OpenOptions::new().write(true).open(&p).unwrap().set_len(10).unwrap();
        assert!(save(&Snapshot::from_source(s, Enc::Utf8), &q, None, false).is_err());
        assert_eq!(std::fs::read(&q).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_late_change_of_access_is_not_undone_by_a_save() {
        let d = folder("grant-change");
        let path = d.join("source.txt");
        std::fs::write(&path, b"initial").unwrap();
        let old = Stamp::of_path(&path).unwrap();
        let before = access_list(&path).unwrap();
        let _change = scoped(&CHANGE_ACCESS, true);
        let result = save(&snap(b"edit".to_vec()), &path, Some(old.into()), false);
        assert!(!CHANGE_ACCESS.get());
        assert!(matches!(result, Err(SaveError::Io(e)) if e.to_string().contains("存取權限")));
        assert_eq!(std::fs::read(&path).unwrap(), b"initial");
        assert_eq!(Stamp::of_path(&path).unwrap(), old);
        assert_ne!(access_list(&path).unwrap(), before);
        assert_eq!(files_in(&d), [path]);
        std::fs::remove_dir_all(d).unwrap();
    }

    fn stream(p: &Path, name: &str) -> PathBuf {
        let mut s = p.as_os_str().to_owned();
        s.push(":");
        s.push(name);
        s.into()
    }

    #[test]
    fn a_change_to_creation_time_or_indexing_only_stops_publication() {
        for local in [false, true] {
            for creation in [false, true] {
                let area = crate::session::tests::Area::new();
                let path = area.0.join("original");
                std::fs::write(&path, b"old").unwrap();
                let before = carried(&std::fs::metadata(&path).unwrap());
                let expected = FileVersion::capture(&path, local).unwrap().unwrap();
                let update = snap(b"new".to_vec());
                let options = SaveOptions { local_only: local, ..Default::default() };
                let _change = scoped(&CHANGE_METADATA, Some(creation));
                let reply = save_checked(&update, &path, expected, None, &Protection::new(false), options);
                assert!(CHANGE_METADATA.take().is_none());
                assert!(matches!(reply, Err(SaveError::Changed)), "{local} {creation}");
                assert_ne!(before, carried(&std::fs::metadata(&path).unwrap()));
                assert_eq!(Stamp::of_path(&path).unwrap(), expected.stamp);
                assert_eq!(std::fs::read(&path).unwrap(), b"old");
                assert_eq!(files_in(&area.0), [path]);
            }
        }
    }

    #[test]
    fn a_directory_listing_failure_does_not_count_as_an_empty_directory() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("regular");
        std::fs::write(&path, b"original").unwrap();
        assert!(list_files(&path).is_err());
        assert!(list_files(&area.0.join("missing")).is_err());
        assert_eq!(list_files(&area.0).unwrap(), [path]);
    }

    #[test]
    fn changed_streams_with_unchanged_main_file_stamp_block_a_save() {
        use std::fs;
        for local in [false, true] {
            for action in ["rewrite", "add", "remove"] {
                let area = crate::session::tests::Area::new();
                let path = area.0.join("source");
                fs::write(&path, b"original").unwrap();
                fs::write(stream(&path, "first"), b"data").unwrap();
                fs::write(stream(&path, "second"), b"other").unwrap();
                let expected = FileVersion::capture(&path, local).unwrap().unwrap();
                let update = snap(b"edited".to_vec());
                let attempt = || {
                    let options = SaveOptions { local_only: local, ..Default::default() };
                    save_checked(&update, &path, expected, None, &Protection::new(false), options)
                };
                let _change = scoped(&CHANGE_STREAM, Some(action));
                let reply = attempt();
                assert!(CHANGE_STREAM.take().is_none());
                assert!(matches!(reply, Err(SaveError::Changed)), "{local} {action}");
                assert_eq!(Stamp::of_path(&path).unwrap(), expected.stamp);
                assert_eq!(fs::read(&path).unwrap(), b"original");
                assert_eq!(files_in(&area.0), std::slice::from_ref(&path));
                let verify = || {
                    assert_eq!(fs::read(stream(&path, "second")).unwrap(), b"other");
                    let first = stream(&path, "first");
                    if action == "remove" {
                        assert!(File::open(first).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
                    } else {
                        assert_eq!(fs::read(first).unwrap(), if action == "rewrite" { b"late" } else { b"data" });
                    }
                    if action == "add" {
                        assert_eq!(fs::read(stream(&path, "third")).unwrap(), b"added");
                    }
                };
                verify();
                assert!(attempt().is_ok());
                assert_eq!(fs::read(&path).unwrap(), b"edited");
                verify();
            }
        }
    }

    #[test]
    fn a_restricted_save_keeps_every_stream() {
        // Under Wine there are no streams.
        if wine() {
            return;
        }
        let d = folder("streams");
        let p = d.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        // Without any stream first.
        assert!(save_local(&snap(b"one".to_vec()), &p, None, false).is_ok());
        assert_eq!(std::fs::read(&p).unwrap(), b"one");

        let streams = [
            ("Zone.Identifier", b"[ZoneTransfer]\r\nZoneId=3\r\n".to_vec()),
            ("with space", b"spaced".to_vec()),
            ("中文 名稱", "內容".into()),
            ("empty", Vec::new()),
            ("long", (0..200_000u32).map(|i| (i % 251) as u8).collect()),
        ];
        for (name, content) in &streams {
            std::fs::write(stream(&p, name), content).unwrap();
        }
        assert!(save_local(&snap(b"two".to_vec()), &p, None, false).is_ok());
        assert_eq!(std::fs::read(&p).unwrap(), b"two");
        for (name, content) in &streams {
            assert_eq!(&std::fs::read(stream(&p, name)).unwrap(), content, "{name}");
        }
        assert_eq!(files_in(&d), std::slice::from_ref(&p));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The list of these is longer than the first buffer asked with.
    #[test]
    fn a_restricted_save_keeps_a_long_list_of_streams() {
        if wine() {
            return;
        }
        let d = folder("many-streams");
        let p = d.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        let names: Vec<String> = (0..400).map(|i| format!("{}{i:03}", "s".repeat(197))).collect();
        for name in &names {
            std::fs::write(stream(&p, name), &name[190..]).unwrap();
        }
        assert!(save_local(&snap(b"new".to_vec()), &p, None, false).is_ok());
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        for name in &names {
            assert_eq!(std::fs::read(stream(&p, name)).unwrap(), &name.as_bytes()[190..]);
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn streams_are_read_from_the_open_file_not_its_name() {
        if wine() {
            return;
        }
        let d = folder("by-handle");
        let (p, moved, to) = (d.join("a.txt"), d.join("moved.txt"), d.join("to.txt"));
        std::fs::write(&p, "old").unwrap();
        std::fs::write(stream(&p, "mark"), "original").unwrap();
        let original = File::open(&p).unwrap();
        std::fs::rename(&p, &moved).unwrap();
        std::fs::write(&p, "another").unwrap();
        std::fs::write(stream(&p, "mark"), "another").unwrap();
        std::fs::write(stream(&p, "extra"), "another").unwrap();

        copy_held_streams(&original, &File::create_new(&to).unwrap()).unwrap();
        assert_eq!(std::fs::read(stream(&to, "mark")).unwrap(), b"original");
        assert!(!stream(&to, "extra").exists());
        drop(original);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_save_keeps_what_belongs_to_the_file() {
        let d = folder("keep");
        let p = d.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        let icacls = Command::new("icacls").arg(&p).args(["/inheritance:r", "/grant", "*S-1-1-0:F", "/deny", "*S-1-5-7:R"]).output();
        // Under Wine there are no real permissions, streams or creation times.
        let wine = wine();
        let real = !wine;
        assert!(wine || icacls.unwrap().status.success());
        let mark = d.join("a.txt:Zone.Identifier");
        if real {
            std::fs::write(&mark, "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        }
        unsafe { SetFileAttributesW(PCWSTR(wide(&p).as_ptr()), FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_ARCHIVE) }.unwrap();
        std::thread::sleep(Duration::from_millis(1100));
        let look = || std::fs::metadata(&p).map(|m| (m.creation_time(), m.file_attributes())).unwrap();
        let (before, acl) = (look(), access_list(&p).unwrap());
        save(&snap(b"new".to_vec()), &p, Some(Stamp::of_path(&p).unwrap().into()), false).ok().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(access_list(&p).unwrap(), acl);
        if real {
            assert_eq!(look(), before);
            assert!(acl.starts_with('P') && acl.contains(";AN)"), "{acl}");
            assert!(std::fs::read_to_string(&mark).unwrap().contains("ZoneId=3"));
        }
        assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1);
        println!("checked with real permissions and streams: {real}");
        let _ = std::fs::remove_dir_all(&d);
    }

    fn icacls(p: &Path, args: &[&str]) -> bool {
        Command::new("icacls").arg(p).args(args).output().unwrap().status.success()
    }
    /// Makes someone else the owner, which takes an elevated test run. CI has one.
    fn give_away(p: &Path, to: &str) -> bool {
        let done = !wine() && icacls(p, &["/setowner", to]);
        if !done {
            assert!(wine() || std::env::var_os("GITHUB_ACTIONS").is_none(), "cannot change an owner in CI");
            let _ = writeln!(io::stderr(), "SKIPPED: changing a file's owner needs an elevated run");
        }
        done
    }

    #[test]
    fn another_owner_is_put_back_where_the_system_allows() {
        let d = folder("owner-back");
        let path = d.join("theirs.txt");
        std::fs::write(&path, b"old").unwrap();
        let mine = access::owner_of(&path).unwrap();
        let user = Command::new("whoami").args(["/user", "/fo", "csv", "/nh"]).output().unwrap();
        let user = String::from_utf8_lossy(&user.stdout);
        let user = format!("*{}", user.trim().rsplit(',').next().unwrap().trim_matches('"'));
        // New files belong to the user or to Administrators: take the other one.
        let other = [user.as_str(), "*S-1-5-32-544"].into_iter().any(|sid| give_away(&path, sid) && access::owner_of(&path).unwrap() != mine);
        if !other {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "no second owner to try");
            return;
        }
        let before = access::sddl(&path).unwrap();
        save(&snap(b"new".to_vec()), &path, Some(Stamp::of_path(&path).unwrap().into()), false).ok().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(access::sddl(&path).unwrap(), before);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn taking_over_someone_elses_file_needs_consent() {
        let d = folder("owner-ask");
        let path = d.join("theirs.txt");
        std::fs::write(&path, b"old").unwrap();
        let mine = access::owner_of(&path).unwrap();
        if !give_away(&path, "*S-1-5-19") {
            return;
        }
        let theirs = access::owner_of(&path).unwrap();
        let list = access_list(&path).unwrap();
        let was = Stamp::of_path(&path).unwrap();
        let attempt = |accept| {
            save_checked(&snap(b"new".to_vec()), &path, was.into(), None, &Protection::new(false), SaveOptions { owner: accept, ..Default::default() })
        };
        let keep = scoped(&KEEP_OWNER, true);
        let Err(SaveError::Owner(Some(v), sid)) = attempt(None) else { panic!("owner not requested") };
        assert_eq!(v.stamp, was);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(Stamp::of_path(&path).unwrap(), was);
        assert_eq!(access::owner_of(&path).unwrap(), theirs);
        assert_eq!(files_in(&d), std::slice::from_ref(&path));
        let saved = attempt(Some(&sid));
        drop(keep);
        assert!(saved.is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert_eq!(access::owner_of(&path).unwrap(), mine);
        assert_eq!(access_list(&path).unwrap(), list);
        assert_eq!(files_in(&d), std::slice::from_ref(&path));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn consent_to_one_owner_is_not_consent_to_another_with_the_same_stamp() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("owner");
        std::fs::write(&path, b"original").unwrap();
        let mine = access::owner_of(&path).unwrap();
        if !give_away(&path, "*S-1-5-19") {
            return;
        }
        let expected = FileVersion::capture(&path, false).unwrap().unwrap();
        let update = snap(b"edited".to_vec());
        let attempt = |owner| {
            save_checked(&update, &path, expected, None, &Protection::new(false), SaveOptions { owner, ..Default::default() })
        };
        let keep = scoped(&KEEP_OWNER, true);
        let Err(SaveError::Owner(Some(first), sid)) = attempt(None) else { panic!("first question") };
        assert_eq!(first.stamp, expected.stamp);
        assert!(give_away(&path, "*S-1-5-20"));
        assert_eq!(Stamp::of_path(&path).unwrap(), first.stamp);
        let second = access::owner_of(&path).unwrap();
        let Err(SaveError::Owner(Some(again), new_sid)) = attempt(Some(&sid)) else { panic!("second question") };
        assert!(sid != new_sid);
        assert_eq!(again.stamp, first.stamp);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        assert_eq!(access::owner_of(&path).unwrap(), second);
        assert_eq!(files_in(&area.0), std::slice::from_ref(&path));
        let saved = attempt(Some(&new_sid));
        drop(keep);
        assert!(saved.is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), b"edited");
        assert_eq!(access::owner_of(&path).unwrap(), mine);
    }

    #[test]
    fn an_explicit_integrity_label_is_not_lost_on_replacement() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("label");
        std::fs::write(&path, b"original").unwrap();
        if !icacls(&path, &["/setintegritylevel", "L"]) {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "integrity label fixture required in CI");
            return;
        }
        let before = FileVersion::capture(&path, false).unwrap().unwrap();
        let rights = access::Descriptor::of(&File::open(&path).unwrap()).unwrap();
        assert!(!rights.labels().unwrap().is_empty());
        let outcome = save(&snap(b"edit".to_vec()), &path, Some(before), false);
        assert!(matches!(outcome, Err(SaveError::NoTemp(e)) if e.to_string().contains("完整性標籤")));
        assert_eq!(Stamp::of_path(&path).unwrap(), before.stamp);
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        rights.require(&File::open(&path).unwrap()).unwrap();
        assert_eq!(files_in(&area.0), [path]);
    }

    #[test]
    fn owner_rights_rule_out_a_change_of_owner() {
        let d = folder("owner-rights");
        let path = d.join("theirs.txt");
        std::fs::write(&path, b"old").unwrap();
        if !wine() {
            assert!(icacls(&path, &["/grant", "*S-1-3-4:F"]));
        }
        if !give_away(&path, "*S-1-5-19") {
            return;
        }
        let was = Stamp::of_path(&path).unwrap();
        let keep = scoped(&KEEP_OWNER, true);
        let sid = access::Descriptor::of(&File::open(&path).unwrap()).unwrap().owner_sid().unwrap();
        for accept in [None, Some(&sid)] {
            let result = save_checked(&snap(b"new".to_vec()), &path, was.into(), None, &Protection::new(false), SaveOptions { owner: accept, ..Default::default() });
            assert!(matches!(result, Err(SaveError::NoTemp(e)) if e.to_string().contains("另存新檔")));
        }
        drop(keep);
        assert_eq!(std::fs::read(&path).unwrap(), b"old");
        assert_eq!(files_in(&d), std::slice::from_ref(&path));
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Moving keeps what a file inherited where it was, which may differ from
    /// what its new folder gives. A save must change neither way round.
    #[test]
    fn a_moved_file_keeps_its_access() {
        if wine() {
            return;
        }
        for (name, more) in [("moved-from-more", "a"), ("moved-to-more", "b")] {
            let d = folder(name);
            let (a, b) = (d.join("a"), d.join("b"));
            std::fs::create_dir_all(&a).unwrap();
            std::fs::create_dir_all(&b).unwrap();
            assert!(icacls(&d.join(more), &["/grant", "*S-1-5-19:(OI)(CI)R"]));
            std::fs::write(a.join("f.txt"), b"old").unwrap();
            let path = b.join("f.txt");
            std::fs::rename(a.join("f.txt"), &path).unwrap();
            let before = access::sddl(&path).unwrap();
            let was = Stamp::of_path(&path).unwrap();
            assert!(save(&snap(b"new".to_vec()), &path, Some(was.into()), false).is_ok(), "{before}");
            assert_eq!(std::fs::read(&path).unwrap(), b"new");
            assert_eq!(access::sddl(&path).unwrap(), before);
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn a_pinned_original_stays_writable_while_the_new_file_is_written() {
        let d = folder("pinned-shared");
        let path = d.join("log.txt");
        std::fs::write(&path, b"old").unwrap();
        let was = FileVersion::capture(&path, true).unwrap().unwrap();
        let _write = scoped(&WRITABLE, Some(false));
        let result = save_local(&snap(b"new".to_vec()), &path, Some(was), false);
        assert_eq!(WRITABLE.replace(None), Some(true));
        assert!(result.is_ok());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_save_through_links_verifies_the_original_destination_on_each_attempt() {
        use std::fs;
        use std::os::windows::fs::symlink_file;

        let area = crate::session::tests::Area::new();
        let root = &area.0;
        let (a, b) = (root.join("first.txt"), root.join("second.txt"));
        let (alias, next) = (root.join("alias"), root.join("next"));
        fs::write(&a, b"first").unwrap();
        fs::write(&b, b"second").unwrap();
        symlink_file(&a, &next).unwrap();
        symlink_file("next", &alias).unwrap();
        let before = FileVersion::capture(&alias, false).unwrap().unwrap();
        let other = Stamp::of_path(&b).unwrap();
        let edit = snap(b"updated".to_vec());
        assert!(save_local(&edit, &alias, Some(before), false).is_err());
        assert!(save_new(&edit, &alias, &Protection::new(false)).is_err());
        assert_eq!(Stamp::of_path(&a).unwrap(), before.stamp);
        assert!(REDIRECT.take().is_none());
        let _redirect = scoped(&REDIRECT, Some((next.clone(), b.clone())));
        let result = save(&edit, &alias, Some(before), false);
        assert!(REDIRECT.take().is_none());
        assert!(matches!(result, Err(SaveError::Changed)));
        assert_eq!(Stamp::of_path(&a).unwrap(), before.stamp);
        assert_eq!(Stamp::of_path(&b).unwrap(), other);
        assert_eq!(fs::read(&a).unwrap(), b"first");
        assert_eq!(fs::read(&alias).unwrap(), b"second");
        assert_eq!(files_in(root).len(), 4);

        // The person has now confirmed the new destination.
        let current = FileVersion::capture(&alias, false).unwrap().unwrap();
        let saved = save(&edit, &alias, Some(current), false).ok().unwrap();
        assert_eq!(Stamp::of_path(&alias).unwrap(), saved.stamp);
        assert_eq!(fs::read(&a).unwrap(), b"first");
        assert_eq!(fs::read(&b).unwrap(), b"updated");
        assert!(fs::symlink_metadata(alias).unwrap().is_symlink());
        assert!(fs::symlink_metadata(next).unwrap().is_symlink());
        assert_eq!(files_in(root).len(), 4);
    }

    #[test]
    fn saving_a_relative_link_across_a_junction_confirms_the_opened_chain() {
        use std::fs;
        use std::os::windows::fs::symlink_file;
        let area = crate::session::tests::Area::new();
        let left = area.0.join("left");
        let right = area.0.join("right");
        let real = right.join("real");
        let via = left.join("via");
        fs::create_dir(&left).unwrap();
        fs::create_dir_all(&real).unwrap();
        junction(&via, &real);
        let direct = real.join("entry");
        let alias = via.join("entry");
        symlink_file(r"..\next", &direct).unwrap();
        fs::write(right.join("data"), b"right").unwrap();
        symlink_file("data", right.join("next")).unwrap();

        // The same symlink object has two different parents for '..'.
        // Establish the actual Windows destinations independently of save.
        let original = FileVersion::capture(&direct, false).unwrap().unwrap();
        let edit = snap(b"updated".to_vec());
        assert_eq!(fs::read(&direct).unwrap(), b"right");
        assert!(is_missing(&fs::read(&alias).unwrap_err()));
        assert!(matches!(save(&edit, &alias, Some(original), false), Err(SaveError::Io(e)) if is_missing(&e)));
        assert!(!left.join("next").exists());
        let next = left.join("next");
        fs::write(&next, b"unrelated").unwrap();
        assert_eq!(fs::read(&alias).unwrap(), b"unrelated");
        assert!(matches!(save(&edit, &alias, Some(original), false), Err(SaveError::Changed)));
        assert_eq!(fs::read(&next).unwrap(), b"unrelated");
        assert_eq!(fs::read(&direct).unwrap(), b"right");
        fs::remove_file(&next).unwrap();
        let data = left.join("data");
        fs::write(&data, b"left").unwrap();
        symlink_file("data", &next).unwrap();
        let source = FileVersion::capture(&alias, false).unwrap().unwrap();
        assert_eq!(fs::read(&alias).unwrap(), b"left");
        assert_eq!(fs::read(&direct).unwrap(), b"right");
        assert!(matches!(save(&edit, &alias, Some(original), false), Err(SaveError::Changed)));

        // Even an intervening link to the same file must be rechecked.
        assert!(REDIRECT.take().is_none());
        let _redirect = scoped(&REDIRECT, Some((next.clone(), data.clone())));
        let result = save(&edit, &alias, Some(source), false);
        assert!(REDIRECT.take().is_none());
        assert!(matches!(result, Err(SaveError::Changed)));
        assert_eq!(Stamp::of_path(&data).unwrap(), source.stamp);
        assert_eq!(fs::read(&alias).unwrap(), b"left");
        assert_eq!(files_in(&left).len(), 3);
        let saved = save(&edit, &alias, Some(source), false).ok().unwrap();
        assert_eq!(Stamp::of_path(&alias).unwrap(), saved.stamp);
        assert_eq!(fs::read(&data).unwrap(), b"updated");
        assert_eq!(Stamp::of_path(&direct).unwrap(), original.stamp);
        assert_eq!(fs::read(&direct).unwrap(), b"right");
        assert!(fs::symlink_metadata(&direct).unwrap().is_symlink());
        assert!(fs::symlink_metadata(&next).unwrap().is_symlink());
        assert_eq!(files_in(&left).len(), 3);
        assert_eq!(files_in(&right).len(), 3);
        fs::remove_dir(via).unwrap();
    }

    #[test]
    fn a_save_rejects_an_indirect_stream_pipe_or_link_cycle() {
        use std::fs;
        use std::os::windows::fs::symlink_file;

        let area = crate::session::tests::Area::new();
        let alias = area.0.join("alias");
        let next = area.0.join("next");
        let base = area.0.join("base.txt");
        fs::write(&base, b"kept").unwrap();
        symlink_file(&next, &alias).unwrap();
        let edit = snap(b"edited".to_vec());
        for target in [
            area.0.join("base.txt:stream"),
            PathBuf::from(r"\\localhost\pipe\fastedit-invalid-target"),
            alias.clone(),
        ] {
            symlink_file(target, &next).unwrap();
            let result = save(&edit, &alias, None, false);
            assert!(
                matches!(result, Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput)
            );
            assert_eq!(fs::read(&base).unwrap(), b"kept");
            assert_eq!(files_in(&area.0).len(), 3);
            fs::remove_file(&next).unwrap();
        }
    }

    #[test]
    fn a_snapshot_check_starts_at_zero_and_requires_the_entire_saved_version() {
        use std::io::{Seek, SeekFrom};

        let area = crate::session::tests::Area::new();
        let path = area.0.join("source");
        for bytes in [Vec::new(), vec![b'x'; (256 << 10) + 3]] {
            std::fs::write(&path, &bytes).unwrap();
            let before = FileVersion::capture(&path, false).unwrap().unwrap();
            let saved = snap(bytes.clone());
            let mut handle = open_shared(&path).unwrap();
            handle.seek(SeekFrom::Start(2)).unwrap();
            let compare = |cancel, until| {
                matches_snapshot(&handle, before.stamp, &saved, cancel, until).unwrap()
            };
            assert!(compare(None, None));
            assert!(compare(None, None));
            assert!(!compare(None, Some(Instant::now())));
            let stop = AtomicBool::new(true);
            assert!(!compare(Some(&stop), None));
            let mut longer = bytes;
            longer.push(b'y');
            std::fs::write(&path, &longer).unwrap();
            assert!(!compare(None, None));
            assert!(!before.matches(&handle, None, None).unwrap());
            if !saved.is_empty() {
                std::fs::write(&path, b"short").unwrap();
                assert!(!compare(None, None));
                assert!(!before.matches(&handle, None, None).unwrap());
            }
        }
    }

    #[test]
    fn only_files_on_disks_and_shares() {
        for bad in [r"\\.\pipe\x", r"\\localhost\pipe\x", r"\\.\C:", r"\\?\GLOBALROOT\Device\Null", "COM1", "NUL", r"C:\a.txt:hidden"] {
            assert!(disk_path(Path::new(bad)).is_err(), "{bad}");
            assert!(open(Path::new(bad), Arc::new(|| {})).is_err(), "{bad}");
            assert!(save(&snap(b"x".to_vec()), Path::new(bad), None, false).is_err(), "{bad}");
        }
        for good in ["a.txt", r"C:\a b\c.txt", r"\\server\share\x.log", r"\\?\C:\x"] {
            assert!(disk_path(Path::new(good)).is_ok(), "{good}");
        }
        assert!(open(&crate::session::tests::test_root(), Arc::new(|| {})).is_err());
    }

    #[test]
    fn overwriting_in_place() {
        let d = folder("place");
        let p = d.join("a.txt");
        std::fs::write(&p, "a longer old content").unwrap();
        let was = Stamp::of_path(&p).unwrap();
        let alias = d.join("alias.txt");
        std::fs::hard_link(&p, &alias).unwrap();
        let new = snap(b"new".to_vec());
        assert!(matches!(save(&new, &p, Some(was.into()), false), Err(SaveError::NoTemp(_))));
        assert!(save_new(&new, &p, &Protection::new(false)).is_err());
        for file in [&p, &alias] {
            assert_eq!(std::fs::read(file).unwrap(), b"a longer old content");
            assert_eq!(Stamp::of_path(file).unwrap(), was);
        }
        std::fs::remove_file(alias).unwrap();
        let written = save(&new, &p, Some(was.into()), false).ok().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(Stamp::of_path(&p).unwrap(), written.stamp);
        assert_ne!(written.stamp.id, was.id);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_new_name_cannot_take_a_file_that_arrives_during_the_write() {
        let d = folder("late");
        let name = d.join("result.txt");
        let temp = d.join("pending");
        let mut pending = PendingFile::new(&temp, false).unwrap();
        pending.file.write_all(b"mine").unwrap();
        let staged = real_path(&pending.file).unwrap();
        assert!(pending
            .publish(&staged, &name, None, None, &Protection::new(false), |_, _| {
                std::fs::write(&name, b"theirs")?;
                Ok(None)
            })
            .is_err());
        assert_eq!(std::fs::read(&name).unwrap(), b"theirs");
        assert!(!temp.exists());
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn pinned_saves_keep_the_next_version_and_refuse_a_redirected_parent() {
        let d = folder("pinned-save");
        let base = d.join("real");
        std::fs::create_dir(&base).unwrap();
        let name = base.join("edit.txt");
        std::fs::write(&name, b"unchanged").unwrap();
        let before = Stamp::of_path(&name).unwrap();
        let write = |p: &Path, value: &[u8], stamp: Stamp| save_local(&snap(value.to_vec()), p, Some(stamp.into()), false).map(|w| w.stamp);
        let next = write(&name, b"one", before).ok().unwrap();
        assert_eq!(next, Stamp::of_path(&name).unwrap());
        let last = write(&name, b"two", next).ok().unwrap();
        assert_eq!(last, Stamp::of_path(&name).unwrap());
        let alias = d.join("alias");
        junction(&alias, &base);
        assert!(write(&alias.join("edit.txt"), b"wrong", last).is_err());
        assert_eq!(std::fs::read(&name).unwrap(), b"two");
        std::fs::remove_dir(&alias).unwrap();
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn saved_fingerprint_covers_every_buffer_and_the_short_last_write() {
        let d = folder("fingerprint");
        let path = d.join("data.bin");
        let mut input = vec![b'z'; (4 << 20) + 3];
        input[0] = 0;
        input[(4 << 20) - 1] = 0xff;
        input[(4 << 20)..].copy_from_slice(b"end");
        let wanted = crate::memory::sha256(&input).unwrap();
        // Independently computed for this fixture. Comparing two calls to
        // the same provider alone could miss a common chunking mistake.
        assert_eq!(wanted, [
            0x17, 0x86, 0x00, 0xa5, 0xec, 0xd6, 0x59, 0x90, 0x58, 0xf0, 0xc3, 0x59, 0x79, 0x4b, 0xaa, 0x07,
            0x00, 0xc9, 0x71, 0x49, 0x9b, 0x46, 0x4b, 0x75, 0x42, 0x72, 0xf3, 0x97, 0x19, 0x93, 0x24, 0x39,
        ]);
        let result = save_new(&snap(input.clone()), &path, &Protection::new(false)).ok().unwrap();
        assert_eq!(result.digest, Some(wanted));
        assert_eq!(std::fs::read(&path).unwrap(), input);
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn someone_elses_change_is_not_overwritten() {
        let d = folder("changed");
        let p = d.join("a.txt");
        std::fs::write(&p, "one").unwrap();
        let was = Stamp::of_path(&p).unwrap();
        std::fs::write(&p, "theirs").unwrap();
        assert!(matches!(save(&snap(b"mine".to_vec()), &p, Some(was.into()), false), Err(SaveError::Changed)));
        assert!(save_new(&snap(b"mine".to_vec()), &p, &Protection::new(false)).is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"theirs");
        // Deleted in the meantime counts as changed too.
        std::fs::remove_file(&p).unwrap();
        assert!(matches!(save(&snap(b"mine".to_vec()), &p, Some(was.into()), false), Err(SaveError::Changed)));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Gives a drive letter back when the test ends, however it ends.
    struct Subst(String);
    impl Drop for Subst {
        fn drop(&mut self) {
            let _ = Command::new("subst").args([&self.0, "/d"]).status();
        }
    }

    /// A folder given a letter of its own is the folder.
    #[test]
    fn a_substituted_drive_is_the_same_disk() {
        let d = folder("subst");
        let p = d.join("a.txt");
        std::fs::write(&p, "x").unwrap();
        let drive = ('H'..='Z').rev().map(|c| format!("{c}:")).find(|l| !Path::new(&format!("{l}\\")).exists()).expect("a free letter");
        assert!(Command::new("subst").arg(&drive).arg(&d).status().unwrap().success());
        let drive = Subst(drive);
        assert_eq!(same_file(&p, Path::new(&format!("{}\\a.txt", drive.0))), Some(true));
        drop(drive);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn foreground_tail_does_not_wait_for_another_files_indexer() {
        use crate::{app::App, opening::Load};
        use std::sync::mpsc::channel;
        use windows::Win32::Foundation::HWND;

        let d = folder("busy-scanner");
        let path = d.join("synthetic.log");
        let mut f = File::create_new(&path).unwrap();
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(SMALL_FILE)).unwrap();
        f.write_all(b"end").unwrap();
        drop(f);

        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let (page, loaded) = channel();
        let o = open(&path, Arc::new(move || page.send(()).unwrap())).unwrap();
        let (ready, started) = channel();
        let (resume, paused) = channel();
        let timeout = Duration::from_secs(10);
        // Hold the one large-file scan slot on this volume until after
        // the foreground reader has delivered the actual last bytes.
        background::scan_job(&path, 0, true, move || {
            ready.send(()).unwrap();
            let _ = paused.recv();
        }).unwrap();
        started.recv_timeout(timeout).unwrap();
        let seen = a.tab().buf.doc.revision();
        a.open_ended(a.active, Ok(o), path.clone(), seen, (0, 0), Load::Here);
        loaded.recv_timeout(timeout).unwrap();
        let b = &a.tab().buf;
        assert_eq!(b.progress.load(Ordering::Relaxed), 0);
        assert_eq!(&*b.source.chunk(SMALL_FILE, Access::Cached).unwrap(), b"end");
        b.cancel.store(true, Ordering::Relaxed);
        crate::watch::unwatch(a.id());
        drop(a);
        let (done, drained) = channel();
        background::scan_job(&path, 0, true, move || done.send(()).unwrap()).unwrap();
        resume.send(()).unwrap();
        drained.recv_timeout(timeout).unwrap();
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(d).unwrap();
    }

    #[test]
    fn opening_keeps_a_first_utf8_character_across_the_sample_boundary() {
        let area = crate::session::tests::Area::new();
        let path = area.0.join("sample.txt");
        for text in ["中", "🙂"] {
            for prefix in 1..text.len() {
                let mut input = vec![b'x'; 64 * 1024 - prefix];
                input.extend_from_slice(text.as_bytes());
                std::fs::write(&path, input).unwrap();
                let o = open(&path, Arc::new(|| {})).unwrap();
                assert_eq!(o.enc, Enc::Utf8);
                assert!(!o.guess);
                assert!(matches!(scan(&o, &AtomicBool::new(false), &|_| {}), Scan::Done { enc: Enc::Utf8, stray: false }));
            }
        }
    }

    #[test]
    fn only_a_foreground_large_file_reads_a_single_tail_page() {
        let d = folder("tail");
        let path = d.join("synthetic.log");
        let (send, recv) = std::sync::mpsc::channel();
        let notify = Arc::new(move || send.send(()).unwrap());
        let f = File::create_new(&path).unwrap();
        f.set_len(4096).unwrap();
        drop(f);
        let small = open(&path, notify.clone()).unwrap();
        assert!(!small.prefetch_tail);
        small.warm_tail(true);
        assert!(recv.try_recv().is_err());
        drop(small);

        // Extend a zero-filled fixture without writing a large buffer.
        let tail = 123;
        OpenOptions::new().write(true).open(&path).unwrap().set_len(SMALL_FILE + tail).unwrap();
        let large = open(&path, notify).unwrap();
        assert!(large.prefetch_tail);
        let initial = large.source.cached_bytes();
        assert_eq!(initial, fastedit_core::source::PAGE);
        large.warm_tail(false);
        assert_eq!(large.source.cached_bytes(), initial);
        assert!(recv.try_recv().is_err());
        large.warm_tail(true);
        recv.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(large.source.cached_bytes(), initial + tail as usize);
        assert_eq!(&*large.source.chunk(SMALL_FILE, Access::Cached).unwrap(), &[0; 123]);
        large.warm_tail(true);
        assert!(recv.try_recv().is_err());
        drop(large);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(d).unwrap();
    }

    /// A mapped drive and the share's own name lead to one file. The share and the drive
    /// are made by tools/test-with-share.ps1, which names them in the environment.
    #[test]
    fn a_mapped_drive_and_its_share_are_one_file() {
        let (Ok(share), Ok(drive)) = (std::env::var("FASTEDIT_TEST_SHARE"), std::env::var("FASTEDIT_TEST_DRIVE")) else {
            assert!(std::env::var_os("GITHUB_ACTIONS").is_none(), "loopback SMB fixture required in CI");
            // Written past the harness, which keeps what `println!` says to itself.
            let _ = writeln!(io::stderr(), "SKIPPED a_mapped_drive_and_its_share_are_one_file: no FASTEDIT_TEST_SHARE and FASTEDIT_TEST_DRIVE");
            return;
        };
        assert!(share.strip_prefix(r"\\localhost\fastedit-test-").is_some_and(|id|
            id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit())
        ));
        let name = format!("same-{:032x}.txt", u128::from_be_bytes(new_id().unwrap()));
        let (mapped, direct) = (Path::new(&drive).join(&name), Path::new(&share).join(&name));
        File::create_new(&direct).unwrap().write_all(b"x").unwrap();
        assert_eq!(same_file(&mapped, &direct), Some(true));
        assert!(!fixed_drive(&mapped));
        assert!(!fixed_drive(&direct));
        let was = Stamp::of_path(&mapped).unwrap();
        assert_eq!(open_elsewhere(&direct, &[(was, Probe::new(&mapped, false))], vec![]), Elsewhere::Yes);
        interruption::locked_share(&direct);
        std::fs::remove_file(&direct).unwrap();
    }
}
