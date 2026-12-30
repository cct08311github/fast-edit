//! Carry a file's named streams, including the download zone, over to the file
//! that will replace it. A partial enumeration or a short copy is not evidence
//! that all streams survived.
use super::{real_path, replacement_identity, store::win32_error, Stamp};
use crate::instance::local::nt_open;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::mem::offset_of;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Wdk::Storage::FileSystem::{FILE_CREATE, FILE_OPEN};
use windows::Win32::Foundation::{
    ERROR_HANDLE_EOF, ERROR_INSUFFICIENT_BUFFER, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
    ERROR_MORE_DATA, ERROR_NOT_SUPPORTED, HANDLE,
};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::SystemServices::FILE_NAMED_STREAMS;

// The list of one file's streams, in words of 8 bytes: 64 KiB, at most 1 MiB.
const FIRST_LIST: usize = 1 << 13;
const LONGEST_LIST: usize = 1 << 17;

/// For a restricted save: no file name is used, only the two open files.
/// `before` runs ahead of each stream that is created.
pub(super) fn copy_held(
    original: &File, to: &File, before: &dyn Fn() -> io::Result<()>, check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    // Each named stream has its own sharing checks. Hold off writers for
    // the whole read, including changes that would not alter its size.
    let share = FILE_SHARE_READ | FILE_SHARE_DELETE;
    for (name, size) in list(original)? {
        check()?;
        if !is_named(&name)? {
            continue;
        }
        let from = nt_open(Some(original), &name, FILE_GENERIC_READ, share, FILE_OPEN)?;
        copy(from, size, before, check, || nt_open(Some(to), &name, FILE_GENERIC_WRITE, share, FILE_CREATE))?;
    }
    Ok(())
}

pub(super) fn local(file: &File) -> bool {
    real_path(file).is_ok_and(|path| crate::instance::local_disk_name(&path))
}

fn named(path: &Path, name: &[u16]) -> std::ffi::OsString {
    let mut s = path.as_os_str().to_owned();
    s.push(std::ffi::OsString::from_wide(name));
    s
}

fn stream_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.share_mode((FILE_SHARE_READ | FILE_SHARE_DELETE).0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0);
    options
}

/// A normal save can still use the handles on a local disk. Some file
/// servers require names when opening individual streams.
pub(super) fn copy_named(
    original: &File, from: &Path, target: &File, to: &Path,
    before: &dyn Fn() -> io::Result<()>, check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    if local(original) {
        return copy_held(original, target, before, check);
    }
    copy_by_name(original, from, target, to, before, check)
}

fn copy_by_name(
    original: &File, from: &Path, target: &File, to: &Path,
    before: &dyn Fn() -> io::Result<()>, check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    // Enumerate the open file even if the name has been reused by a file
    // with fewer streams. A stream handle must refer to that same file.
    for (name, size) in list(original)? {
        check()?;
        if !is_named(&name)? {
            continue;
        }
        let src = reader(original, Some(from), &name)?;
        copy(src, size, before, check, || create_stream(target, to, &name))?;
    }
    Ok(())
}

/// CREATE_NEW proves ownership of this stream only. If the base name
/// changed before creation, undo that empty stream through its own handle.
/// Never reopen the path for cleanup or touch a pre-existing stream.
fn create_stream(target: &File, to: &Path, name: &[u16]) -> io::Result<File> {
    // Creating an ADS on a missing base name can also create the base.
    let observed = super::attribute_options().custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(to)?;
    require_file(target, &observed)?;
    let dst = stream_options().access_mode((FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE).0)
        .create_new(true).write(true).open(named(to, name))?;
    verify_created(target, dst, super::delete)
}

fn verify_created(target: &File, dst: File, remove: impl FnOnce(&File) -> io::Result<()>) -> io::Result<File> {
    if let Err(error) = require_file(target, &dst) {
        let cleanup = match remove(&dst) {
            Ok(()) => "已標記移除新建的空資料流，請確認目的資料夾是否留下空白檔案。".into(),
            Err(e) => format!("清理失敗，可能留下空白檔案或資料流。{e}"),
        };
        return Err(io::Error::new(error.kind(), format!("{error}。{cleanup}")));
    }
    Ok(dst)
}

fn reader(file: &File, path: Option<&Path>, name: &[u16]) -> io::Result<File> {
    if let Some(path) = path {
        let stream = stream_options().read(true).open(named(path, name))?;
        require_file(file, &stream)?;
        Ok(stream)
    } else {
        nt_open(Some(file), name, FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE, FILE_OPEN)
    }
}

/// Session and preference records only own the unnamed stream. Never
/// replace a file that would discard data we cannot account for.
pub(super) fn require_private_record(file: &File) -> io::Result<()> {
    for (name, _) in list(file)? {
        if is_named(&name)? {
            return Err(io::Error::new(io::ErrorKind::Unsupported, "私用紀錄另有附加資料流"));
        }
    }
    Ok(())
}

fn catalog(file: &File) -> io::Result<Vec<(Vec<u16>, i64)>> {
    let mut streams = Vec::new();
    for (name, size) in list(file)? {
        if is_named(&name)? {
            streams.push((name, size));
        }
    }
    streams.sort_unstable();
    Ok(streams)
}

/// The readers exclude writers until the caller finishes the last
/// enumeration, permissions and link checks, then releases them for rename.
pub(super) struct Verified {
    names: Vec<(Vec<u16>, i64)>,
    readers: Vec<(File, File)>,
}

impl Verified {
    pub(super) fn current(&self, original: &File, target: &File) -> io::Result<bool> {
        Ok(catalog(original)? == self.names && catalog(target)? == self.names)
    }
}

/// Compare all bytes on every publication attempt, even when neither
/// the main file's timestamp nor the sizes of its streams have changed.
pub(super) fn verify(
    original: &File, target: &File, paths: Option<(&Path, &Path)>, check: impl Fn() -> io::Result<()>,
) -> io::Result<Option<Verified>> {
    check()?;
    let names = catalog(original)?;
    let mut held = Verified { names, readers: Vec::new() };
    if held.names != catalog(target)? {
        return Ok(None);
    }
    if held.names.is_empty() {
        return Ok(Some(held));
    }
    let mut a = vec![0; 64 * 1024];
    let mut b = vec![0; a.len()];
    for (name, size) in &held.names {
        check()?;
        let mut source = reader(original, paths.map(|p| p.0), name)?;
        let mut staged = reader(target, paths.map(|p| p.1), name)?;
        let mut left = u64::try_from(*size).map_err(|_| io::ErrorKind::InvalidData)?;
        while left != 0 {
            check()?;
            let n = left.min(a.len() as u64) as usize;
            source.read_exact(&mut a[..n])?;
            staged.read_exact(&mut b[..n])?;
            if a[..n] != b[..n] {
                return Ok(None);
            }
            left -= n as u64;
        }
        if source.read(&mut [0])? != 0 || staged.read(&mut [0])? != 0 {
            return Ok(None);
        }
        held.readers.push((source, staged));
    }
    Ok(Some(held))
}

/// The main stream and a named stream differ in length and spelling.
/// Compare file IDs and the actual volume or share, never just the name.
fn require_file(base: &File, candidate: &File) -> io::Result<()> {
    let invalid = || io::Error::other("無法確認附加資料流所屬的檔案，已停止存檔");
    if !super::disk_handle(candidate) || !candidate.metadata()?.is_file() {
        return Err(invalid());
    }
    let expected = replacement_identity(Stamp::of(base)?)?;
    if replacement_identity(Stamp::of(candidate)?)? != expected {
        return Err(invalid());
    }
    let a = real_path(base)?;
    let b = real_path(candidate)?;
    if !same_stream_volume(&a, &b) {
        return Err(invalid());
    }
    Ok(())
}

/// The file IDs have already matched. Keep the same device/server/share
/// rules for native names. Escape both inputs reversibly so a surrogate
/// cannot alias a literal escape or a Unicode replacement character.
fn same_stream_volume(a: &Path, b: &Path) -> bool {
    use fastedit_core::filelist::one_file;
    if let (Some(a), Some(b)) = (a.to_str(), b.to_str()) {
        return one_file(Some(true), a, b) == Some(true);
    }
    let escaped = |path: &Path| {
        use std::fmt::Write;
        let mut text = String::new();
        for unit in char::decode_utf16(path.as_os_str().encode_wide()) {
            match unit {
                Ok('%') => text.push_str("%%"),
                Ok(ch) => text.push(ch),
                Err(e) => write!(text, "%{:04x}", e.unpaired_surrogate()).unwrap(),
            }
        }
        text
    };
    one_file(Some(true), &escaped(a), &escaped(b)) == Some(true)
}

fn copy(
    mut from: File, size: i64, before: &dyn Fn() -> io::Result<()>, check: &dyn Fn() -> io::Result<()>,
    to: impl FnOnce() -> io::Result<File>,
) -> io::Result<()> {
    let mut left = u64::try_from(size).map_err(|_| io::ErrorKind::InvalidData)?;
    check()?;
    before()?;
    check()?;
    let mut to = to()?;
    while left > 0 {
        check()?;
        let block = left.min(1 << 20);
        if io::copy(&mut (&mut from).take(block), &mut to)? != block {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        left -= block;
    }
    check()?;
    if from.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    check()?;
    to.sync_all()
}

/// Whether this is a stream to copy. The unnamed one is the content itself.
fn is_named(name: &[u16]) -> io::Result<bool> {
    if name.iter().copied().eq("::$DATA".encode_utf16()) {
        return Ok(false);
    }
    if name.first() != Some(&58) || name.get(1).is_none_or(|&unit| unit == 58)
        || name.iter().any(|&c| matches!(c, 0 | 47 | 92))
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(true)
}

fn unsupported(error: &windows::core::Error) -> bool {
    [ERROR_INVALID_PARAMETER, ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED]
        .iter().any(|code| code.to_hresult() == error.code())
}

/// A file system that cannot list streams must be one that has none.
fn without_streams(original: &File, refused: windows::core::Error) -> io::Result<()> {
    let mut flags = 0;
    // SAFETY: the handle is live and only the flags result is requested.
    unsafe { GetVolumeInformationByHandleW(HANDLE(original.as_raw_handle()), None, None, None, Some(&mut flags), None) }
        .map_err(win32_error)?;
    check_volume(flags, refused)
}

fn check_volume(flags: u32, refused: windows::core::Error) -> io::Result<()> {
    if flags & FILE_NAMED_STREAMS == 0 {
        Ok(())
    } else {
        Err(win32_error(refused))
    }
}

/// The names and sizes of the streams of an open file.
fn list(file: &File) -> io::Result<Vec<(Vec<u16>, i64)>> {
    list_with(file, |words| {
        let bytes = std::mem::size_of_val(words) as u32;
        // SAFETY: the handle is open and the buffer, aligned to 8, is of the size passed.
        unsafe {
            GetFileInformationByHandleEx(HANDLE(file.as_raw_handle()), FileStreamInfo, words.as_mut_ptr().cast(), bytes)
        }
    })
}

fn list_with(
    file: &File, mut query: impl FnMut(&mut [u64]) -> windows::core::Result<()>,
) -> io::Result<Vec<(Vec<u16>, i64)>> {
    let mut words = vec![0u64; FIRST_LIST];
    loop {
        let bytes = words.len() * size_of::<u64>();
        let asked = query(&mut words);
        let Err(e) = asked else {
            // SAFETY: the same initialized memory, seen as bytes while `words` is borrowed.
            return parse(unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), bytes) });
        };
        let code = e.code();
        if code == ERROR_HANDLE_EOF.to_hresult() {
            return Ok(Vec::new());
        }
        if unsupported(&e) {
            return without_streams(file, e).map(|()| Vec::new());
        }
        let short = code == ERROR_MORE_DATA.to_hresult() || code == ERROR_INSUFFICIENT_BUFFER.to_hresult();
        if !short || words.len() >= LONGEST_LIST {
            return Err(win32_error(e));
        }
        words = vec![0; words.len() * 2];
    }
}

/// Reads a chain of `FILE_STREAM_INFO`, trusting none of its lengths.
fn parse(mut entry: &[u8]) -> io::Result<Vec<(Vec<u16>, i64)>> {
    const HEADER: usize = offset_of!(FILE_STREAM_INFO, StreamName);
    let bad = || io::Error::from(io::ErrorKind::InvalidData);
    let mut found = Vec::new();
    loop {
        let header = entry.get(..HEADER).ok_or_else(bad)?;
        let number = |at: usize| u32::from_le_bytes(std::array::from_fn(|i| header[at + i])) as usize;
        let next = number(offset_of!(FILE_STREAM_INFO, NextEntryOffset));
        let length = number(offset_of!(FILE_STREAM_INFO, StreamNameLength));
        let at = offset_of!(FILE_STREAM_INFO, StreamSize);
        let size = i64::from_le_bytes(std::array::from_fn(|i| header[at + i]));
        if size < 0 {
            return Err(bad());
        }
        let name = entry[HEADER..].get(..length).filter(|_| length % 2 == 0).ok_or_else(bad)?;
        found.push((name.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(), size));
        if next == 0 {
            return Ok(found);
        }
        // Onwards past this entry, to another aligned one inside the buffer.
        if next % 8 != 0 || next < HEADER + length {
            return Err(bad());
        }
        entry = entry.get(next..).ok_or_else(bad)?;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn entry(next: u32, length: u32, size: i64, name: &str) -> Vec<u8> {
        let mut b = Vec::new();
        b.extend(next.to_le_bytes());
        b.extend(length.to_le_bytes());
        b.extend(size.to_le_bytes());
        b.extend([0; 8]);
        b.extend(name.encode_utf16().flat_map(u16::to_le_bytes));
        b
    }

    fn utf16(name: &str) -> Vec<u16> {
        name.encode_utf16().collect()
    }

    fn stream(path: &Path, name: &str) -> std::path::PathBuf {
        let mut value = path.as_os_str().to_owned();
        value.push(":");
        value.push(name);
        value.into()
    }

    /// Reuse the verified loopback SMB fixture and the actual save path.
    pub(in crate::files) fn on_share(path: &Path) {
        use crate::files::{save, FileVersion, SaveError};
        use fastedit_core::{Enc, Snapshot, Source};
        use std::fs;
        let mark = stream(path, "Zone.Identifier");
        let empty = stream(path, "empty");
        let zone = b"[ZoneTransfer]\r\nZoneId=3\r\n";
        fs::write(&mark, zone).unwrap();
        fs::write(&empty, b"").unwrap();
        let expected = FileVersion::capture(path, false).unwrap().unwrap();
        let edit = Snapshot::from_source(Source::from_bytes(b"changed".to_vec(), Enc::Utf8), Enc::Utf8);
        match save(&edit, path, Some(expected), false) {
            Ok(written) => assert_eq!(Stamp::of_path(path).unwrap(), written.stamp),
            Err(SaveError::Io(e) | SaveError::NoTemp(e)) => panic!("SMB stream copy: {e}"),
            Err(_) => panic!("SMB replacement failed"),
        }
        assert_eq!(fs::read(path).unwrap(), b"changed");
        assert_eq!(fs::read(mark).unwrap(), zone);
        assert!(fs::read(empty).unwrap().is_empty());
    }

    #[test]
    fn both_stream_routes_wait_for_persistence_and_keep_empty_streams() {
        use crate::files::{delete, spare, PendingFile};
        use std::fs;
        let area = crate::session::tests::Area::new();
        let from = area.0.join("source");
        fs::write(&from, b"source").unwrap();
        fs::write(stream(&from, "note"), b"data").unwrap();
        fs::write(stream(&from, "empty"), b"").unwrap();
        let original = File::open(&from).unwrap();
        for by_name in [false, true] {
            let to = area.0.join(if by_name { "named" } else { "held" });
            let mut pending = PendingFile::new(&to, false).unwrap();
            delete(&pending.file).unwrap();
            let seen = std::cell::Cell::new(0);
            let before = || {
                if seen.get() == 0 {
                    spare(&pending.file)?;
                }
                seen.set(seen.get() + 1);
                Ok(())
            };
            if by_name {
                copy_by_name(&original, &from, &pending.file, &to, &before, &|| Ok(())).unwrap();
            } else {
                copy_held(&original, &pending.file, &before, &|| Ok(())).unwrap();
            }
            assert_eq!(seen.get(), 2);
            pending.cleanup = false;
            drop(pending);
            assert_eq!(fs::read(stream(&to, "note")).unwrap(), b"data");
            assert!(fs::read(stream(&to, "empty")).unwrap().is_empty());
        }
    }

    #[test]
    fn verified_streams_are_held_until_the_last_enumeration_on_both_routes() {
        use std::fs;
        let area = crate::session::tests::Area::new();
        let from = area.0.join("source");
        let to = area.0.join("target");
        for path in [&from, &to] {
            fs::write(path, b"base").unwrap();
            fs::write(stream(path, "first"), b"one").unwrap();
            fs::write(stream(path, "second"), vec![b'x'; 150_000]).unwrap();
        }
        let source = File::open(&from).unwrap();
        let staged = File::open(&to).unwrap();
        for by_name in [false, true] {
            let names = by_name.then_some((from.as_path(), to.as_path()));
            let checked = verify(&source, &staged, names, || Ok(())).unwrap().unwrap();
            assert!(checked.current(&source, &staged).unwrap());
            for path in [&from, &to] {
                let writer = OpenOptions::new().write(true).open(stream(path, "first"));
                assert_eq!(writer.unwrap_err().raw_os_error(), Some(32));
            }
            let addition = stream(&from, "late");
            fs::write(&addition, b"extra").unwrap();
            assert!(!checked.current(&source, &staged).unwrap());
            drop(checked);
            fs::remove_file(addition).unwrap();
            fs::write(stream(&to, "first"), b"two").unwrap();
            assert!(verify(&source, &staged, names, || Ok(())).unwrap().is_none());
            fs::write(stream(&to, "first"), b"one").unwrap();
        }
    }

    #[test]
    fn both_routes_reject_one_sided_streams_and_propagate_cancellation() {
        use std::fs;
        let area = crate::session::tests::Area::new();
        let from = area.0.join("from");
        let to = area.0.join("to");
        let a = File::create_new(&from).unwrap();
        let b = File::create_new(&to).unwrap();
        let extra = stream(&to, "extra");
        for by_name in [false, true] {
            let paths = by_name.then_some((from.as_path(), to.as_path()));
            assert!(verify(&a, &b, paths, || Ok(())).unwrap().is_some());
            let stopped = verify(&a, &b, paths, || Err(io::ErrorKind::Interrupted.into()));
            assert!(stopped.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            fs::write(&extra, b"").unwrap();
            assert!(verify(&a, &b, paths, || Ok(())).unwrap().is_none());
            let swapped = by_name.then_some((to.as_path(), from.as_path()));
            assert!(verify(&b, &a, swapped, || Ok(())).unwrap().is_none());
            let input = stream(&from, "extra");
            fs::write(&input, b"").unwrap();
            let started = std::cell::Cell::new(false);
            let error = verify(&a, &b, paths, || {
                if started.replace(true) { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }
            });
            assert!(error.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            fs::remove_file(&input).unwrap();
            fs::remove_file(&extra).unwrap();
        }
    }

    #[test]
    fn a_cancelled_stream_copy_stops_partway_and_before_sync() {
        let area = crate::session::tests::Area::new();
        let from = area.0.join("input");
        let to = area.0.join("partial");
        for size in [1, 2 << 20] {
            std::fs::write(&from, vec![b'x'; size]).unwrap();
            let output = File::create(&to).unwrap();
            let check = || {
                if output.metadata()?.len() > 0 {
                    Err(io::ErrorKind::Interrupted.into())
                } else {
                    Ok(())
                }
            };
            let result = copy(File::open(&from).unwrap(), size as i64, &|| Ok(()), &check, || output.try_clone());
            assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
            let got = output.metadata().unwrap().len();
            drop(output);
            assert!(got > 0 && (size == 1 || got < size as u64));
            std::fs::remove_file(&to).unwrap();
        }
    }

    #[test]
    fn missing_base_or_failed_stream_cleanup_does_not_hide_the_original_error() {
        let area = crate::session::tests::Area::new();
        let base = area.0.join("wanted");
        let other = area.0.join("unrelated");
        let file = File::create_new(&base).unwrap();
        let name = utf16(":extra:$DATA");
        assert!(create_stream(&file, &other, &name).is_err());
        assert!(!other.try_exists().unwrap());
        std::fs::write(&other, b"original").unwrap();
        let named = stream(&other, "extra");
        let output = File::create_new(&named).unwrap();
        let failure = verify_created(&file, output, |_| Err(io::Error::from_raw_os_error(64))).unwrap_err();
        let message = failure.to_string();
        assert!(message.contains("無法確認附加資料流") && message.contains("清理失敗") && message.contains("64"));
        assert_eq!(std::fs::read(&other).unwrap(), b"original");
        assert_eq!(std::fs::metadata(&named).unwrap().len(), 0);
    }

    #[test]
    fn a_new_stream_on_the_wrong_file_is_undone_by_handle_only() {
        use std::fs;
        let area = crate::session::tests::Area::new();
        let desired = File::create_new(area.0.join("destination")).unwrap();
        let other = area.0.join("other");
        fs::write(&other, b"unrelated").unwrap();
        let name = utf16(":extra:$DATA");
        let path = stream(&other, "extra");
        assert!(create_stream(&desired, &other, &name).is_err());
        let output = stream_options().access_mode((FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE).0)
            .create_new(true).write(true).open(&path).unwrap();
        // Model the name changing between the precheck and creation.
        let rejected = verify_created(&desired, output, super::super::delete).unwrap_err();
        assert!(rejected.to_string().contains("附加資料流"), "{rejected}");
        assert!(File::open(&path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        fs::write(&path, b"keep").unwrap();
        assert!(create_stream(&desired, &other, &name).is_err());
        assert_eq!(fs::read(&path).unwrap(), b"keep");
        assert_eq!(fs::read(other).unwrap(), b"unrelated");
    }

    #[test]
    fn a_native_stream_path_still_requires_a_known_volume_or_share() {
        let raw = |root: &str, unit, suffix: &str| {
            let words: Vec<_> = root.encode_utf16().chain([unit]).chain(suffix.encode_utf16()).collect();
            std::path::PathBuf::from(std::ffi::OsString::from_wide(&words))
        };
        for (volume, other) in [
            (r"\Device\HarddiskVolume7\", r"\Device\HarddiskVolume8\"),
            (r"\Device\Mup\server\one\", r"\Device\Mup\server\two\"),
        ] {
            let base = raw(volume, 0xd800, "");
            let companion = raw(volume, 0xd800, ":extra:$DATA");
            assert!(same_stream_volume(&base, &companion));
            assert!(!same_stream_volume(&base, &raw(other, 0xd800, ":extra:$DATA")));
            assert!(!same_stream_volume(&base, &raw(r"\other\", 0xd800, ":extra:$DATA")));
        }
        let first = raw(r"\Device\Mup\server\", 0xd800, r"\file");
        for other in [
            raw(r"\Device\Mup\server\", 0xd801, r"\file:extra"),
            raw(r"\Device\Mup\server\", 0xfffd, r"\file:extra"),
            r"\Device\Mup\server\%d800\file:extra".into(),
        ] {
            assert!(!same_stream_volume(&first, &other));
        }
    }

    #[test]
    fn enumeration_grows_until_one_mib_but_never_accepts_a_partial_reply() {
        let area = crate::session::tests::Area::new();
        let original = File::create_new(area.0.join("list")).unwrap();
        for code in [ERROR_MORE_DATA, ERROR_INSUFFICIENT_BUFFER] {
            let mut sizes = Vec::new();
            let result = list_with(&original, |words| {
                sizes.push(std::mem::size_of_val(words));
                Err(code.into())
            });
            assert_eq!(result.unwrap_err().raw_os_error(), Some(code.0 as i32));
            assert_eq!(sizes, [64, 128, 256, 512, 1024].map(|k| k * 1024));
        }
    }

    #[test]
    fn an_active_stream_writer_a_failed_handoff_or_an_existing_stream_stops_the_copy() {
        use std::fs;
        let area = crate::session::tests::Area::new();
        let from = area.0.join("source");
        let to = area.0.join("target");
        let input = stream(&from, "note");
        let output = stream(&to, "note");
        fs::write(&from, b"source").unwrap();
        fs::write(&input, b"data").unwrap();
        let original = File::open(&from).unwrap();
        let target = File::create_new(&to).unwrap();
        for by_name in [false, true] {
            let attempt = |before: &dyn Fn() -> io::Result<()>| {
                if by_name {
                    copy_by_name(&original, &from, &target, &to, before, &|| Ok(()))
                } else {
                    copy_held(&original, &target, before, &|| Ok(()))
                }
            };
            let writer = OpenOptions::new().write(true).open(&input).unwrap();
            let busy = attempt(&|| panic!("writer not excluded"));
            assert_eq!(busy.unwrap_err().raw_os_error(), Some(32));
            drop(writer);
            let failed = attempt(&|| Err(io::Error::from_raw_os_error(112)));
            assert_eq!(failed.unwrap_err().raw_os_error(), Some(112));
            assert!(File::open(&output).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
            fs::write(&output, b"other").unwrap();
            assert!(attempt(&|| Ok(())).is_err());
            assert_eq!(fs::read(&output).unwrap(), b"other");
            fs::remove_file(&output).unwrap();
        }
        assert_eq!(fs::read(input).unwrap(), b"data");
    }

    #[test]
    fn a_reused_source_or_destination_name_cannot_supply_or_receive_stream_bytes() {
        use std::fs;
        let area = crate::session::tests::Area::new();
        let from = area.0.join("source");
        let to = area.0.join("target");
        let other = area.0.join("other");
        fs::write(&from, b"source").unwrap();
        fs::write(stream(&from, "note"), b"data").unwrap();
        let original = File::open(&from).unwrap();
        let target = File::create_new(&to).unwrap();
        fs::write(&other, b"foreign").unwrap();
        assert!(copy_by_name(&original, &from, &target, &other, &|| Ok(()), &|| Ok(())).is_err());
        assert!(File::open(stream(&other, "note")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        fs::rename(&from, area.0.join("former")).unwrap();
        fs::write(&from, b"source").unwrap();
        fs::write(stream(&from, "note"), b"fake").unwrap();
        assert!(copy_by_name(&original, &from, &target, &to, &|| panic!("wrong source"), &|| Ok(())).is_err());
        assert!(File::open(stream(&to, "note")).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        assert_eq!(fs::read(other).unwrap(), b"foreign");
    }

    #[test]
    fn stream_errors_match_the_original_win32_categories() {
        for number in [5, 32, 33, 112] {
            let error = win32_error(windows::core::HRESULT::from_win32(number).into());
            assert_eq!(error.raw_os_error(), Some(number as i32));
            assert_eq!(error.kind(), io::Error::from_raw_os_error(number as i32).kind());
        }
    }

    #[test]
    fn a_copy_checks_the_length_before_creating_and_never_copies_an_extra_byte() {
        let area = crate::session::tests::Area::new();
        let original = area.0.join("original");
        let target = area.0.join("new");
        std::fs::write(&original, b"abc").unwrap();
        let result = copy(File::open(&original).unwrap(), -1, &|| panic!("made persistent"), &|| Ok(()), || panic!("created"));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        for (size, expected, bytes) in [
            (0, Some(io::ErrorKind::InvalidData), &b""[..]),
            (2, Some(io::ErrorKind::InvalidData), b"ab"),
            (3, None, b"abc"),
            (4, Some(io::ErrorKind::UnexpectedEof), b"abc"),
        ] {
            let result = copy(File::open(&original).unwrap(), size, &|| Ok(()), &|| Ok(()), || File::create(&target));
            assert_eq!(result.err().map(|e| e.kind()), expected);
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
        }
    }

    #[test]
    fn only_unsupported_list_operations_can_fall_back_to_volume_flags() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        let area = crate::session::tests::Area::new();
        let path = area.0.join("named");
        let file = File::create_new(&path).unwrap();
        let extra = stream(&path, "note");
        std::fs::write(&extra, b"original").unwrap();
        for code in [ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER] {
            assert!(unsupported(&code.to_hresult().into()));
            assert!(check_volume(0, code.into()).is_ok());
            let rejected = check_volume(FILE_NAMED_STREAMS, code.into()).unwrap_err();
            assert_eq!(rejected.raw_os_error(), Some(code.0 as i32));
            let refused = list_with(&file, |_| Err(code.into())).unwrap_err();
            assert_eq!(refused.raw_os_error(), Some(code.0 as i32));
        }
        assert_eq!(std::fs::read(extra).unwrap(), b"original");
        for code in [ERROR_ACCESS_DENIED, ERROR_HANDLE_EOF, ERROR_MORE_DATA] {
            assert!(!unsupported(&code.to_hresult().into()));
        }
    }

    #[test]
    fn a_stream_list_is_read_entry_by_entry() {
        let mut list = entry(40, 14, 3, "::$DATA");
        list.resize(40, 0);
        list.extend(entry(0, 8, 5, ":a b"));
        assert_eq!(parse(&list).unwrap(), [(utf16("::$DATA"), 3), (utf16(":a b"), 5)]);
    }

    #[test]
    fn a_malformed_stream_list_is_refused() {
        assert!(parse(&entry(0, 4, -1, ":a")).is_err());
        let good = entry(0, 4, 1, ":a");
        for cut in 0..good.len() {
            assert!(parse(&good[..cut]).is_err(), "cut at {cut}");
        }
        let padded = |next, length| {
            let mut list = entry(next, length, 1, ":a");
            list.resize(64, 0);
            list
        };
        for (next, length) in [
            (0, 3),           // half a character
            (0, 42),          // a name past the end
            (0, u32::MAX - 1),
            (8, 4),           // back into this entry
            (24, 4),          // over its name
            (33, 4),          // not aligned
            (64, 4),          // no room for the next one
            (72, 4),          // past the end
            (u32::MAX - 7, 4),
        ] {
            assert!(parse(&padded(next, length)).is_err(), "{next}, {length}");
        }
        for name in ["", ":", "::", "::$data", "a", ":a/b", r":a\b", ":a\0"] {
            assert!(is_named(&utf16(name)).is_err(), "{name:?}");
        }
        assert!(!is_named(&utf16("::$DATA")).unwrap() && is_named(&utf16(":a:$DATA")).unwrap());
    }
}
