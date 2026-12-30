//! Explicit, same-volume changes to the original file. Run off the UI thread.
use super::{outside_private, store, Stamp};
use crate::instance::local::{self, Pinned};
use std::fs::OpenOptions;
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HANDLE};
use windows::Win32::Storage::FileSystem::*;

/// Keep the file and every ancestor pinned until the operation returns.
/// A stamp without a trustworthy volume and file ID cannot authorize a change.
fn checked(path: &Path, expected: Stamp, access: FILE_ACCESS_RIGHTS) -> io::Result<(Pinned, u32)> {
    if expected.identity.is_none() {
        return Err(io::Error::other("無法確認原檔的識別碼，請重新載入檔案"));
    }
    let pin = local::for_change(path, access)?;
    let file = pin.file();
    outside_private(file)?;
    if Stamp::of(file)? != expected {
        return Err(io::Error::other("原檔已變更，請重新載入檔案"));
    }
    let info = super::information(file)?;
    if info.nNumberOfLinks != 1 {
        return Err(io::Error::other("無法確認這個檔案只有一個名稱，請檢查硬式連結"));
    }
    Ok((pin, info.dwFileAttributes))
}

/// An existing name can also be an alias of this very file. Never follow
/// a link to find out, and never interpret an access error as absence.
fn absent(path: &Path) -> io::Result<()> {
    let result = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL | FILE_FLAG_BACKUP_SEMANTICS).0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(path);
    match result {
        Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND.0 as i32) => Ok(()),
        Err(e) => Err(e),
        Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "這個名稱已存在，請使用其他名稱")),
    }
}

pub fn rename(from: &Path, to: &Path, expected: Stamp) -> io::Result<Stamp> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidInput, "請在原資料夾內指定不同且有效的檔名");
    let name = to.file_name().ok_or_else(invalid)?;
    let old = from.to_str().ok_or_else(invalid)?;
    let new = to.to_str().ok_or_else(invalid)?;
    if from.parent() != to.parent() || !fast_protocol::is_path_accepted(new) || fastedit_core::filelist::same_path(old, new) {
        return Err(invalid());
    }
    let (pin, _) = checked(from, expected, DELETE)?;
    // Use the same direct device and pinned parents as the source. Never
    // resolve a drive letter a second time, even for the existence check.
    let destination = pin.path().with_file_name(name);
    absent(&destination)?;
    // The kernel must still reject a destination created after our check.
    // This is the last fallible operation. Renaming does not change the stamp.
    store::rename(pin.file(), &destination, false)?;
    Ok(expected)
}

fn readonly_flags(attributes: u32, readonly: bool) -> u32 {
    // FileBasicInfo cannot set storage properties such as encryption,
    // compression or sparse storage. Do not count them as settable bits.
    let keep = FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM | FILE_ATTRIBUTE_ARCHIVE
        | FILE_ATTRIBUTE_TEMPORARY | FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_NOT_CONTENT_INDEXED;
    let flags = attributes & keep.0;
    // NORMAL is valid only on its own. Zero means leave attributes unchanged.
    if readonly {
        flags | FILE_ATTRIBUTE_READONLY.0
    } else if flags == 0 {
        FILE_ATTRIBUTE_NORMAL.0
    } else {
        flags
    }
}

#[derive(Debug)]
pub enum ChangeError {
    Rejected(io::Error),
    /// FileBasicInfo succeeded. The new state could not be verified.
    Unconfirmed(io::Error),
}

impl From<io::Error> for ChangeError {
    fn from(e: io::Error) -> Self {
        Self::Rejected(e)
    }
}

fn attribute_flags(attributes: u32, readonly: bool) -> io::Result<u32> {
    if attributes & (FILE_ATTRIBUTE_PINNED | FILE_ATTRIBUTE_UNPINNED).0 != 0 {
        return Err(io::Error::other("檔案有雲端保留設定，未變更唯讀屬性"));
    }
    Ok(readonly_flags(attributes, readonly))
}

fn verify_attribute(observed: io::Result<bool>, readonly: bool) -> Result<(), ChangeError> {
    if observed.map_err(ChangeError::Unconfirmed)? != readonly {
        return Err(ChangeError::Unconfirmed(io::Error::other("讀回的唯讀屬性與要求不符")));
    }
    Ok(())
}

pub fn attribute(path: &Path, expected: Stamp, readonly: bool) -> Result<Stamp, ChangeError> {
    let (pin, attributes) = checked(path, expected, FILE_WRITE_ATTRIBUTES)?;
    if (attributes & FILE_ATTRIBUTE_READONLY.0 != 0) == readonly {
        return Ok(expected);
    }
    let flags = attribute_flags(attributes, readonly)?;
    let file = pin.file();
    write_attribute(file, flags)?;
    verify_attribute(file.metadata().map(|m| m.permissions().readonly()), readonly)?;
    Ok(expected)
}

fn write_attribute(file: &std::fs::File, flags: u32) -> io::Result<()> {
    // Zero time fields preserve the existing times. Change this handle only,
    // never a path that could identify a different file by now.
    let info = FILE_BASIC_INFO { FileAttributes: flags, ..Default::default() };
    let size = std::mem::size_of_val(&info) as u32;
    // SAFETY: FileBasicInfo accepts exactly this structure. The input and
    // the handle both remain alive through the synchronous call.
    unsafe { SetFileInformationByHandle(HANDLE(file.as_raw_handle()), FileBasicInfo, (&info as *const FILE_BASIC_INFO).cast(), size) }
        .map_err(store::win32_error)
}

#[cfg(test)]
mod tests;
