//! Opening, copying, watching and saving. Everything here runs off the UI thread.
use fastedit_core::encoding::detect;
use fastedit_core::source::{open_shared, read_full_at};
use fastedit_core::{Access, Enc, Snapshot, Source, SMALL_FILE};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{LocalFree, FILETIME, HANDLE, HLOCAL};
use windows::Win32::Security::Authorization::*;
use windows::Win32::Security::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, SHGetKnownFolderPath, KF_FLAG_DEFAULT};

/// What tells one version of a file from another.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Stamp {
    pub len: u64,
    pub modified: u64,
    pub id: (u32, u64),
}
impl Stamp {
    pub fn of(f: &File) -> io::Result<Stamp> {
        let m = f.metadata()?;
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        let id = match unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) } {
            Ok(()) => (i.dwVolumeSerialNumber, (i.nFileIndexHigh as u64) << 32 | i.nFileIndexLow as u64),
            Err(_) => (0, 0),
        };
        Ok(Stamp { len: m.len(), modified: m.last_write_time(), id })
    }
    pub fn of_path(p: &Path) -> io::Result<Stamp> {
        Stamp::of(&open_shared(p)?)
    }
}

pub struct Opened {
    pub path: PathBuf,
    pub stamp: Stamp,
    pub source: Arc<Source>,
    pub enc: Enc,
    /// The head was plain ASCII, so the encoding may still turn out differently.
    pub guess: bool,
}

pub fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8)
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
    let f = open_shared(p)?;
    if unsafe { GetFileType(HANDLE(f.as_raw_handle())) } != FILE_TYPE_DISK || !f.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "這不是一般檔案"));
    }
    Ok(f)
}

/// Reads just enough to show the first screen.
pub fn open(path: &Path, on_page: Arc<dyn Fn() + Send + Sync>) -> io::Result<Opened> {
    let full = disk_path(path)?;
    let path = full.as_path();
    let file = open_regular(path)?;
    let stamp = Stamp::of(&file)?;
    let mut head = vec![0; stamp.len.min(64 * 1024) as usize];
    read_full_at(&file, 0, &mut head)?;
    let found = detect(&head);
    let source = Source::from_file(path, file, stamp.len, on_page);
    if stamp.len > 0 {
        source.chunk(0, Access::Block);
    }
    Ok(Opened { path: path.to_owned(), stamp, source, enc: found.unwrap_or(Enc::Utf8), guess: found.is_none() })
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
        let same = |a: io::Result<Stamp>| a.is_ok_and(|s| s == o.stamp);
        if o.source.load_all(cancel).is_err() || !same(Stamp::of_path(&o.path)) {
            return Scan::Failed;
        }
    }
    if !o.source.build_index(o.enc, threads(), cancel, progress) {
        return Scan::Failed;
    }
    let Some(at) = o.source.not_utf8().filter(|_| o.enc == Enc::Utf8) else {
        return Scan::Done { enc: o.enc, stray: false };
    };
    if !o.guess {
        return Scan::Done { enc: o.enc, stray: true };
    }
    let mut b = vec![0; (o.stamp.len - at).min(256 * 1024) as usize];
    let enc = o.source.read_at(at, &mut b).ok().and_then(|_| detect(&b)).unwrap_or(Enc::Utf8);
    // A newline is one 0x0A byte in all of these, so the index stays valid.
    let enc = if enc.unit() == 1 { enc } else { Enc::Utf8 };
    Scan::Done { enc, stray: enc == Enc::Utf8 }
}

/// The person's own folder; Windows lets nobody else but administrators read it.
pub fn data_dir() -> io::Result<PathBuf> {
    let dir = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None)?;
        let s = p.to_string();
        CoTaskMemFree(Some(p.0 as _));
        PathBuf::from(s.map_err(io::Error::other)?).join("FastEdit")
    };
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}
/// Removes private copies left by a crash or power loss. Returns where content is kept
/// that an earlier save could not write.
pub fn tidy() -> Option<PathBuf> {
    let dir = data_dir().ok()?;
    for f in std::fs::read_dir(dir.join("copies")).into_iter().flatten().flatten() {
        // A copy in use by another window cannot be opened exclusively.
        if OpenOptions::new().read(true).share_mode(0).open(f.path()).is_ok() {
            let _ = std::fs::remove_file(f.path());
        }
    }
    let kept = dir.join("saves");
    std::fs::read_dir(&kept).ok()?.next().map(|_| kept)
}
fn unique() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
    format!("{:x}-{:x}-{:x}", std::process::id(), t, N.fetch_add(1, Ordering::Relaxed))
}

/// A private local copy, deleted by Windows when the last handle closes.
pub fn local_copy(
    src: &Source,
    enc: Enc,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    on_page: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<Arc<Source>> {
    let dir = data_dir()?.join("copies");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}.tmp", unique()));
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
        .open(&path)?;
    f.set_len(src.len())?; // Fails now, not halfway, when the disk is too full.
    let mut buf = vec![0; 4 << 20];
    let mut at = 0;
    while at < src.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = (src.len() - at).min(buf.len() as u64) as usize;
        src.read_at(at, &mut buf[..n])?;
        f.write_all(&buf[..n])?;
        at += n as u64;
        // Unwritten data must not pile up: it ties up the disk while the user is typing.
        if at % (64 << 20) == 0 || at == src.len() {
            f.sync_data()?;
        }
        progress(at);
    }
    let copy = Source::from_file(&path, f, src.len(), on_page);
    // Counted from the copy itself: the original may have changed while it was read.
    if !copy.build_index(enc, threads(), cancel, &|_| {}) {
        return Err(io::ErrorKind::Interrupted.into());
    }
    Ok(copy)
}

pub enum SaveError {
    /// The file on disk is no longer the one that was opened.
    Changed,
    /// No temporary file can be made next to the target; it could be overwritten directly.
    NoTemp(io::Error),
    Io(String),
}
impl From<io::Error> for SaveError {
    fn from(e: io::Error) -> Self {
        SaveError::Io(e.to_string())
    }
}

fn write_all(s: &Snapshot, f: &mut File) -> io::Result<()> {
    let (mut at, mut buf) = (0, Vec::new());
    while at < s.len() {
        let end = (at + (4 << 20)).min(s.len());
        s.read_into(at, end, &mut buf)?;
        f.write_all(&buf)?;
        at = end;
    }
    f.sync_all()
}

/// The access list of a file in text form, without the flags that only say how it was inherited.
pub fn access_list(p: &Path) -> io::Result<String> {
    let w = wide(p);
    let mut sd = PSECURITY_DESCRIPTOR::default();
    unsafe {
        let e = GetNamedSecurityInfoW(PCWSTR(w.as_ptr()), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, None, None, &mut sd);
        if e.is_err() {
            return Err(io::Error::from_raw_os_error(e.0 as i32));
        }
        let mut t = PWSTR::null();
        let r = ConvertSecurityDescriptorToStringSecurityDescriptorW(sd, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut t, None);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        r?;
        let s = t.to_string().unwrap_or_default();
        let _ = LocalFree(Some(HLOCAL(t.0 as _)));
        let (flags, list) = s.split_at(s.find('(').unwrap_or(s.len()));
        Ok(format!("{}{list}", if flags.contains('P') { "P" } else { "" }))
    }
}
fn copy_access(from: &Path, to: &Path) -> io::Result<()> {
    let want = access_list(from)?;
    if access_list(to)? == want {
        return Ok(());
    }
    let (f, t) = (wide(from), wide(to));
    let mut sd = PSECURITY_DESCRIPTOR::default();
    let mut acl = std::ptr::null_mut();
    let inherit = if want.starts_with('P') { PROTECTED_DACL_SECURITY_INFORMATION } else { UNPROTECTED_DACL_SECURITY_INFORMATION };
    unsafe {
        let what = DACL_SECURITY_INFORMATION;
        let e = GetNamedSecurityInfoW(PCWSTR(f.as_ptr()), SE_FILE_OBJECT, what, None, None, Some(&mut acl), None, &mut sd);
        if e.is_err() {
            return Err(io::Error::from_raw_os_error(e.0 as i32));
        }
        let e = SetNamedSecurityInfoW(PCWSTR(t.as_ptr()), SE_FILE_OBJECT, what | inherit, None, None, Some(acl), None);
        let _ = LocalFree(Some(HLOCAL(sd.0)));
        if e.is_err() {
            return Err(io::Error::from_raw_os_error(e.0 as i32));
        }
    }
    if access_list(to)? == want { Ok(()) } else { Err(io::Error::other("無法保留檔案的存取權限")) }
}
/// Named streams, such as the mark Windows puts on downloaded files.
fn copy_streams(from: &Path, to: &Path) -> io::Result<()> {
    let w = wide(from);
    let mut d = WIN32_FIND_STREAM_DATA::default();
    let Ok(h) = (unsafe { FindFirstStreamW(PCWSTR(w.as_ptr()), FindStreamInfoStandard, &mut d as *mut _ as _, None) }) else {
        return Ok(()); // This file system has none.
    };
    let mut names = vec![];
    loop {
        let n = d.cStreamName.iter().position(|&c| c == 0).unwrap_or(d.cStreamName.len());
        names.push(String::from_utf16_lossy(&d.cStreamName[..n]));
        if unsafe { FindNextStreamW(h, &mut d as *mut _ as _) }.is_err() {
            break;
        }
    }
    let _ = unsafe { FindClose(h) };
    for n in names.iter().filter(|n| *n != "::$DATA") {
        let of = |p: &Path| {
            let mut s = p.as_os_str().to_owned();
            s.push(n);
            s
        };
        io::copy(&mut open_shared(Path::new(&of(from)))?, &mut File::create(of(to))?)?;
    }
    Ok(())
}

/// Writes a complete new file beside the target, gives it the target's permissions, streams,
/// attributes and creation time, and only then puts it in the target's place in one step.
/// (ReplaceFile keeps those by itself, but for a moment there is no file under the name.)
/// `expect` is the version that was opened.
pub fn save(s: &Snapshot, path: &Path, expect: Option<Stamp>, in_place: bool) -> Result<Stamp, SaveError> {
    let path = &disk_path(path)?;
    // Write through a link to the real file instead of replacing the link.
    let real = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.clone(),
    };
    let path = real.as_path();
    let old = match open_regular(path) {
        Ok(f) => Some(f),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    let unchanged = || -> Result<(), SaveError> {
        let now = match Stamp::of_path(path) {
            Ok(n) => Some(n),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        if expect.is_some() && now != expect { Err(SaveError::Changed) } else { Ok(()) }
    };
    let meta = old.as_ref().map(|f| f.metadata()).transpose()?;
    if meta.as_ref().is_some_and(|m| m.permissions().readonly()) {
        return Err(SaveError::Io("這個檔案設為唯讀".into()));
    }
    unchanged()?;
    if in_place {
        return overwrite(s, path, &unchanged);
    }
    if let Some(f) = &old {
        let mut i = BY_HANDLE_FILE_INFORMATION::default();
        if unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut i) }.is_ok() && i.nNumberOfLinks > 1 {
            return Err(SaveError::NoTemp(io::Error::other("這個檔案有多個名稱（硬式連結）")));
        }
    }
    drop(old);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!("~{name}.{}.fastedit-tmp", unique()));
    let attributes = meta.as_ref().map_or(0, |m| m.file_attributes());
    // Nobody else can open the new file while it is written.
    let mut f = match OpenOptions::new()
        .access_mode((FILE_GENERIC_WRITE | FILE_GENERIC_READ).0)
        .create_new(true)
        .write(true)
        .share_mode(0)
        .attributes(attributes & FILE_ATTRIBUTE_ENCRYPTED.0)
        .open(&tmp)
    {
        Ok(f) => f,
        Err(e) if meta.is_some() && e.kind() == io::ErrorKind::PermissionDenied => return Err(SaveError::NoTemp(e)),
        Err(e) => return Err(e.into()),
    };
    let fail = |f: Option<File>, e: SaveError| {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        Err(e)
    };
    if meta.is_some() {
        // Before any content goes in, so it is never readable by more people than the original.
        if let Err(e) = copy_access(path, &tmp) {
            return fail(Some(f), SaveError::NoTemp(e));
        }
        if attributes & FILE_ATTRIBUTE_ENCRYPTED.0 & !f.metadata().map_or(0, |m| m.file_attributes()) != 0 {
            return fail(Some(f), SaveError::Io("無法維持這個檔案的加密".into()));
        }
    }
    if let Err(e) = write_all(s, &mut f) {
        return fail(Some(f), e.into());
    }
    if let Some(m) = &meta {
        let t = m.creation_time();
        let t = FILETIME { dwLowDateTime: t as u32, dwHighDateTime: (t >> 32) as u32 };
        let _ = unsafe { SetFileTime(HANDLE(f.as_raw_handle()), Some(&t), None, None) };
    }
    drop(f);
    if meta.is_some() {
        if let Err(e) = copy_streams(path, &tmp) {
            return fail(None, e.into());
        }
        let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
        let w = wide(&tmp);
        let a = FILE_FLAGS_AND_ATTRIBUTES(attributes & keep.0);
        let a = if a.0 == 0 { FILE_ATTRIBUTE_NORMAL } else { a };
        let _ = unsafe { SetFileAttributesW(PCWSTR(w.as_ptr()), a) };
    }
    // Writing may have taken minutes; look again right before the switch.
    if let Err(e) = unchanged() {
        return fail(None, e);
    }
    let mut tries = 0;
    while let Err(e) = std::fs::rename(&tmp, path) {
        tries += 1;
        if tries == 10 {
            return fail(None, SaveError::Io(format!("{e}（檔案可能正被其他程式使用）")));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    Ok(Stamp::of_path(path)?)
}

/// For folders where no new file may be created. Goes through a local copy, so the
/// target is only touched once the complete content is known to be readable.
fn overwrite(s: &Snapshot, path: &Path, unchanged: &dyn Fn() -> Result<(), SaveError>) -> Result<Stamp, SaveError> {
    let dir = data_dir()?.join("saves");
    std::fs::create_dir_all(&dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let local = dir.join(format!("{}-{name}", unique()));
    let mut l = OpenOptions::new().read(true).write(true).create_new(true).open(&local)?;
    // The copy may have taken minutes; look again before touching the target.
    if let Err(e) = write_all(s, &mut l).map_err(SaveError::from).and_then(|_| unchanged()) {
        drop(l);
        let _ = std::fs::remove_file(&local);
        return Err(e);
    }
    l.seek(SeekFrom::Start(0))?;
    let mut go = || -> io::Result<()> {
        let mut t = OpenOptions::new().write(true).open(path)?;
        let mut buf = vec![0; 1 << 20];
        loop {
            let n = l.read(&mut buf)?;
            if n == 0 {
                break;
            }
            t.write_all(&buf[..n])?;
        }
        t.set_len(s.len())?;
        t.sync_all()
    };
    if let Err(e) = go() {
        return Err(SaveError::Io(format!("{e}\n\n完整內容已保留在：{}", local.display())));
    }
    drop(l);
    let _ = std::fs::remove_file(&local);
    Ok(Stamp::of_path(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;
    use std::time::Duration;

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("fastedit-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn text(c: char) -> Vec<u8> {
        c.to_string().repeat(3_000_000).into_bytes()
    }
    fn snap(b: Vec<u8>) -> Snapshot {
        Snapshot::from_source(Source::from_bytes(b, Enc::Utf8), Enc::Utf8)
    }

    /// Not a test by itself: the process that gets killed below.
    #[test]
    fn save_forever() {
        let Some(p) = std::env::var_os("FASTEDIT_VICTIM") else { return };
        loop {
            for c in ['A', 'B'] {
                let _ = save(&snap(text(c)), Path::new(&p), None, false);
            }
        }
    }
    #[test]
    fn a_killed_save_leaves_a_whole_file() {
        let d = folder("kill");
        let p = d.join("target.txt");
        std::fs::write(&p, text('A')).unwrap();
        let mut seen = [0, 0];
        for i in 0..60u64 {
            let mut c = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "files::tests::save_forever", "--test-threads=1"])
                .env("FASTEDIT_VICTIM", &p)
                .stdout(std::process::Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(40 + i * 7 % 90));
            c.kill().unwrap();
            c.wait().unwrap();
            let now = std::fs::read(&p).expect("the file must always exist");
            assert!(now == text('A') || now == text('B'), "round {i}: {} bytes", now.len());
            seen[(now[0] == b'B') as usize] += 1;
        }
        println!("ended with A, B: {seen:?}");
        let _ = std::fs::remove_dir_all(&d);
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
    fn a_save_keeps_what_belongs_to_the_file() {
        let d = folder("keep");
        let p = d.join("a.txt");
        std::fs::write(&p, "old").unwrap();
        let icacls = Command::new("icacls").arg(&p).args(["/inheritance:r", "/grant", "*S-1-1-0:F", "/deny", "*S-1-5-7:R"]).output();
        // Under Wine there are no real permissions, streams or creation times.
        let wine = unsafe {
            use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
            GetProcAddress(GetModuleHandleW(windows::core::w!("ntdll.dll")).unwrap(), windows::core::s!("wine_get_version")).is_some()
        };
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
        save(&snap(b"new".to_vec()), &p, Some(Stamp::of_path(&p).unwrap()), false).ok().unwrap();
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
        assert!(open(&std::env::temp_dir(), Arc::new(|| {})).is_err());
    }

    #[test]
    fn overwriting_in_place() {
        let d = folder("place");
        let p = d.join("a.txt");
        std::fs::write(&p, "a longer old content").unwrap();
        let was = Stamp::of_path(&p).unwrap();
        save(&snap(b"new".to_vec()), &p, Some(was), true).ok().unwrap();
        assert_eq!(std::fs::read(&p).unwrap(), b"new");
        assert_eq!(Stamp::of_path(&p).unwrap().id, was.id);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn someone_elses_change_is_not_overwritten() {
        let d = folder("changed");
        let p = d.join("a.txt");
        std::fs::write(&p, "one").unwrap();
        let was = Stamp::of_path(&p).unwrap();
        std::fs::write(&p, "theirs").unwrap();
        assert!(matches!(save(&snap(b"mine".to_vec()), &p, Some(was), false), Err(SaveError::Changed)));
        assert!(matches!(save(&snap(b"mine".to_vec()), &p, Some(was), true), Err(SaveError::Changed)));
        assert_eq!(std::fs::read(&p).unwrap(), b"theirs");
        // Deleted in the meantime counts as changed too.
        std::fs::remove_file(&p).unwrap();
        assert!(matches!(save(&snap(b"mine".to_vec()), &p, Some(was), false), Err(SaveError::Changed)));
        let _ = std::fs::remove_dir_all(&d);
    }
}
