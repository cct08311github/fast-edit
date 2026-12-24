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
use windows::core::PCWSTR;
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::*;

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

/// Reads just enough to show the first screen.
pub fn open(path: &Path, on_page: Arc<dyn Fn() + Send + Sync>) -> io::Result<Opened> {
    let file = open_shared(path)?;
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

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA").map_or_else(std::env::temp_dir, PathBuf::from);
    base.join("FastEdit")
}

/// A private local copy, deleted by Windows when the last handle closes.
pub fn local_copy(
    src: &Source,
    cancel: &AtomicBool,
    progress: &dyn Fn(u64),
    on_page: Arc<dyn Fn() + Send + Sync>,
) -> io::Result<Arc<Source>> {
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = data_dir().join("copies");
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{}-{}.tmp", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    let mut f = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .attributes(FILE_ATTRIBUTE_TEMPORARY.0)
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
        progress(at);
    }
    let copy = Source::from_file(&path, f, src.len(), on_page);
    copy.copy_index(src);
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

/// Writes a new file beside the target, then swaps it in with ReplaceFile, which keeps
/// permissions, attributes and creation time. `expect` is the version that was opened.
pub fn save(s: &Snapshot, path: &Path, expect: Option<Stamp>, in_place: bool) -> Result<Stamp, SaveError> {
    // Write through a link to the real file instead of replacing the link.
    let real = match std::fs::symlink_metadata(path) {
        Ok(m) if m.file_type().is_symlink() => std::fs::canonicalize(path)?,
        _ => path.to_owned(),
    };
    let path = real.as_path();
    let current = match Stamp::of_path(path) {
        Ok(c) => Some(c),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e.into()),
    };
    if expect.is_some() && current != expect {
        return Err(SaveError::Changed);
    }
    if in_place {
        return overwrite(s, path);
    }
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let tmp = path.with_file_name(format!("~{name}.{}.fastedit-tmp", std::process::id()));
    // Nobody else can open the new file while it is written; it only gets the target's
    // permissions when it is swapped in.
    let mut f = match OpenOptions::new().write(true).create_new(true).share_mode(0).open(&tmp) {
        Ok(f) => f,
        Err(e) if current.is_some() => return Err(SaveError::NoTemp(e)),
        Err(e) => return Err(e.into()),
    };
    if let Err(e) = write_all(s, &mut f) {
        drop(f);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.into());
    }
    drop(f);
    let done = if current.is_some() {
        let (to, from) = (wide(path), wide(&tmp));
        unsafe {
            ReplaceFileW(PCWSTR(to.as_ptr()), PCWSTR(from.as_ptr()), PCWSTR::null(), REPLACE_FILE_FLAGS(0), None, None)
        }
        .map_err(|e| e.message().to_string())
    } else {
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    };
    if let Err(e) = done {
        // Never delete the only good copy.
        if path.exists() {
            let _ = std::fs::remove_file(&tmp);
            return Err(SaveError::Io(e));
        }
        return Err(SaveError::Io(format!("{e}\n\n內容已保留在：{}", tmp.display())));
    }
    Ok(Stamp::of_path(path)?)
}

/// For folders where no new file may be created. Goes through a local copy, so the
/// target is only touched once the complete content is known to be readable.
fn overwrite(s: &Snapshot, path: &Path) -> Result<Stamp, SaveError> {
    let dir = data_dir().join("saves");
    std::fs::create_dir_all(&dir)?;
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let local = dir.join(format!("{}-{name}", std::process::id()));
    let mut l = OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&local)?;
    write_all(s, &mut l)?;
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
    let _ = std::fs::remove_file(&local);
    Ok(Stamp::of_path(path)?)
}
