//! Carry a file's named streams, including the download zone, over to the file
//! that will replace it. A partial enumeration or a short copy is not evidence
//! that all streams survived.
use super::wide;
use crate::instance::local::nt_open;
use fastedit_core::source::open_shared;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::mem::offset_of;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::core::PCWSTR;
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
pub(super) fn copy_held(original: &File, to: &File, before: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    for (name, size) in list(original)? {
        if !is_named(&name)? {
            continue;
        }
        let from = nt_open(Some(original), &name, FILE_GENERIC_READ, share, FILE_OPEN)?;
        copy(from, size, before, || nt_open(Some(to), &name, FILE_GENERIC_WRITE, share, FILE_CREATE))?;
    }
    Ok(())
}

/// By name, for a save that may follow links. Some file servers do not open a
/// stream relative to a file.
pub(super) fn copy_named(original: &File, from: &Path, to: &Path, before: &dyn Fn() -> io::Result<()>) -> io::Result<()> {
    let w = wide(from);
    let mut d = WIN32_FIND_STREAM_DATA::default();
    // SAFETY: both the input name and the output structure live through each call.
    let h = match unsafe { FindFirstStreamW(PCWSTR(w.as_ptr()), FindStreamInfoStandard, &mut d as *mut _ as _, None) } {
        Ok(h) => h,
        Err(e) if e.code() == ERROR_HANDLE_EOF.to_hresult() => return Ok(()),
        Err(e) if unsupported(&e) => return without_streams(original, e),
        Err(e) => return Err(e.into()),
    };
    let one = |d: &WIN32_FIND_STREAM_DATA| -> io::Result<()> {
        let n = d.cStreamName.iter().position(|&c| c == 0).ok_or(io::ErrorKind::InvalidData)?;
        let name = &d.cStreamName[..n];
        if !is_named(name)? {
            return Ok(());
        }
        let of = |p: &Path| {
            let mut s = p.as_os_str().to_owned();
            s.push(std::ffi::OsString::from_wide(name));
            s
        };
        let src = open_shared(Path::new(&of(from)))?;
        copy(src, d.StreamSize, before, || OpenOptions::new().create_new(true).write(true).open(of(to)))
    };
    let result = loop {
        if let Err(e) = one(&d) {
            break Err(e);
        }
        if let Err(e) = unsafe { FindNextStreamW(h, &mut d as *mut _ as _) } {
            break if e.code() == ERROR_HANDLE_EOF.to_hresult() { Ok(()) } else { Err(e.into()) };
        }
    };
    let _ = unsafe { FindClose(h) };
    result
}

fn copy(mut from: File, size: i64, before: &dyn Fn() -> io::Result<()>, to: impl FnOnce() -> io::Result<File>) -> io::Result<()> {
    let size = u64::try_from(size).map_err(|_| io::ErrorKind::InvalidData)?;
    before()?;
    let mut to = to()?;
    if io::copy(&mut (&mut from).take(size), &mut to)? != size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if from.read(&mut [0])? != 0 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    to.sync_all()
}

/// Whether this is a stream to copy. The unnamed one is the content itself.
fn is_named(name: &[u16]) -> io::Result<bool> {
    if name.iter().copied().eq("::$DATA".encode_utf16()) {
        return Ok(false);
    }
    if name.first() != Some(&58) || name.iter().any(|&c| matches!(c, 0 | 47 | 92)) {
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
    unsafe { GetVolumeInformationByHandleW(HANDLE(original.as_raw_handle()), None, None, None, Some(&mut flags), None) }?;
    if flags & FILE_NAMED_STREAMS == 0 {
        Ok(())
    } else {
        Err(refused.into())
    }
}

/// The names and sizes of the streams of an open file.
fn list(file: &File) -> io::Result<Vec<(Vec<u16>, i64)>> {
    let mut words = vec![0u64; FIRST_LIST];
    loop {
        let bytes = words.len() * size_of::<u64>();
        // SAFETY: the handle is open and the buffer, aligned to 8, is of the size passed.
        let asked = unsafe {
            GetFileInformationByHandleEx(HANDLE(file.as_raw_handle()), FileStreamInfo, words.as_mut_ptr().cast(), bytes as u32)
        };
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
            return Err(e.into());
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
mod tests {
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

    #[test]
    fn a_copy_checks_the_length_before_creating_and_never_copies_an_extra_byte() {
        let area = crate::session::tests::Area::new();
        let original = area.0.join("original");
        let target = area.0.join("new");
        std::fs::write(&original, b"abc").unwrap();
        let result = copy(File::open(&original).unwrap(), -1, &|| panic!("made persistent"), || panic!("created"));
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::InvalidData);
        for (size, expected, bytes) in [
            (0, Some(io::ErrorKind::InvalidData), &b""[..]),
            (2, Some(io::ErrorKind::InvalidData), b"ab"),
            (3, None, b"abc"),
            (4, Some(io::ErrorKind::UnexpectedEof), b"abc"),
        ] {
            let result = copy(File::open(&original).unwrap(), size, &|| Ok(()), || File::create(&target));
            assert_eq!(result.err().map(|e| e.kind()), expected);
            assert_eq!(std::fs::read(&target).unwrap(), bytes);
        }
    }

    #[test]
    fn only_unsupported_list_operations_can_fall_back_to_volume_flags() {
        use windows::Win32::Foundation::ERROR_ACCESS_DENIED;
        for code in [ERROR_INVALID_FUNCTION, ERROR_NOT_SUPPORTED, ERROR_INVALID_PARAMETER] {
            assert!(unsupported(&code.to_hresult().into()));
        }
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
        for name in ["", "a", ":a/b", r":a\b", ":a\0"] {
            assert!(is_named(&utf16(name)).is_err(), "{name:?}");
        }
        assert!(!is_named(&utf16("::$DATA")).unwrap() && is_named(&utf16(":a:$DATA")).unwrap());
    }
}
