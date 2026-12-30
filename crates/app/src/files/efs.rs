//! Keep the destination's existing EFS grants across an atomic save.
//! Only Windows handles key material. Never log names or certificate hashes.
use super::{access::Descriptor, information, is_encrypted, long_id, regular, wide, PendingFile, Stamp};
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Storage::FileSystem::*;

#[derive(PartialEq, Eq)]
pub(super) struct Grants {
    users: Vec<Vec<u8>>,
    recovery: Vec<Vec<u8>>,
}

fn refused() -> io::Error {
    io::Error::other("無法確認原檔的 EFS 授權完整保留，已停止存檔。請另存新檔並確認加密授權。")
}

fn not_acquired(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!(
        "無法確認新建的 EFS 暫存檔，未寫入文件內容。目的資料夾可能留下空白暫存檔，請先確認檔案身分。{error}"
    ))
}

/// Retry only opening the same name, never the creation or grant checks.
fn acquire_with_retry<T>(
    mut open: impl FnMut() -> io::Result<T>,
    mut wait: impl FnMut(std::time::Duration),
) -> io::Result<T> {
    for ms in [10, 20, 40] {
        match open() {
            Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => wait(std::time::Duration::from_millis(ms)),
            result => return result,
        }
    }
    open()
}

/// Bind a name-only operation to a live file, including its volume. A
/// repeated identifier from another disk cannot verify a different name.
pub(super) fn require_name(path: &Path, seen: &File) -> io::Result<()> {
    let named = super::attribute_options()
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .open(path)?;
    require_same_file(&named, seen)
}

fn require_same_file(candidate: &File, seen: &File) -> io::Result<()> {
    if !super::disk_handle(candidate) || !candidate.metadata()?.is_file()
        || crate::instance::local::names_another(candidate)?
        || long_id(candidate) != Some(long_id(seen).ok_or_else(refused)?)
        || super::real_path(candidate)?.as_os_str() != super::real_path(seen)?.as_os_str()
    {
        return Err(refused());
    }
    Ok(())
}

/// Ordinary saves may come through a junction. Only the resolved Win32
/// path, obtained from the open file, is used for EFS queries and creation.
/// Keep its parents and leaf in place during each call. The original entry
/// must still reach this object afterwards. Never open an NT comparison path.
pub(super) fn with_original<T>(path: &Path, seen: &File, call: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let physical = if crate::instance::local_disk_name(&super::real_path(seen)?) {
        super::final_name(seen, VOLUME_NAME_GUID)?
    } else {
        super::disk_path(&super::final_name(seen, VOLUME_NAME_DOS)?)?
    };
    let mut parents = Vec::new();
    for dir in physical.ancestors().skip(1) {
        if parents.len() == 128 {
            return Err(refused());
        }
        parents.push(dir);
    }
    let mut pins = Vec::with_capacity(parents.len());
    for dir in parents.into_iter().rev() {
        let pin = OpenOptions::new()
            .access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0)
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .security_qos_flags(SECURITY_IDENTIFICATION.0)
            .open(dir)
            .map_err(|e| if e.kind() == io::ErrorKind::PermissionDenied {
                io::Error::new(e.kind(), format!("無法列出或核對 EFS 檔案的上層資料夾，請另存至可存取的位置。{e}"))
            } else { e })?;
        if !pin.metadata()?.is_dir() || crate::instance::local::names_another(&pin)? {
            return Err(refused());
        }
        pins.push(pin);
    }
    let held = OpenOptions::new()
        .access_mode((FILE_READ_DATA | FILE_READ_ATTRIBUTES).0)
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
        .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(&physical)?;
    require_same_file(&held, seen)?;
    require_name(path, seen)?;
    let result = call(&physical)?;
    for dir in &pins {
        if crate::instance::local::names_another(dir)? {
            return Err(refused());
        }
    }
    require_same_file(&held, seen)?;
    require_name(path, seen)?;
    Ok(result)
}

fn status(stage: &str, code: u32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        let kind = io::Error::from_raw_os_error(code as i32).kind();
        Err(io::Error::new(kind, format!("{}（{stage}，Windows 錯誤 {code}）", refused())))
    }
}

struct List(*mut ENCRYPTION_CERTIFICATE_HASH_LIST);

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: only a non-null list returned by a successful Windows
        // query is wrapped. All pointed-to data was copied before this drop.
        unsafe { FreeEncryptionCertificateHashList(self.0) };
    }
}

/// Copy certificate identifiers only. The order of entries is not significant.
/// No deduplication: a malformed or changed list must fail closed.
///
/// # Safety
/// The list and all non-null array, certificate and hash pointers must
/// remain valid for their declared lengths for the duration of this call.
unsafe fn identities(list: &ENCRYPTION_CERTIFICATE_HASH_LIST) -> io::Result<Vec<Vec<u8>>> {
    if list.nCert_Hash == 0 {
        return Ok(Vec::new());
    }
    if list.pUsers.is_null() || list.nCert_Hash > 65_536 {
        return Err(refused());
    }
    // SAFETY: see contract. Bound both allocation and offset arithmetic.
    let entries = unsafe { std::slice::from_raw_parts(list.pUsers, list.nCert_Hash as usize) };
    let mut result = Vec::with_capacity(entries.len());
    for &entry in entries {
        // SAFETY: the OS owns the complete list until List::drop.
        let cert = unsafe { entry.as_ref() }.ok_or_else(refused)?;
        let hash = unsafe { cert.pHash.as_ref() }.ok_or_else(refused)?;
        if hash.pbData.is_null() || !(1..=256).contains(&hash.cbData) {
            return Err(refused());
        }
        // SAFETY: storage belongs to the same live Windows result.
        let bytes = unsafe { std::slice::from_raw_parts(hash.pbData, hash.cbData as usize) };
        result.push(bytes.to_vec());
    }
    result.sort_unstable();
    Ok(result)
}

fn empty_list(recovery: bool) -> io::Result<Vec<Vec<u8>>> {
    if recovery { Ok(Vec::new()) } else { Err(refused()) }
}

fn query(path: &Path, recovery: bool) -> io::Result<Vec<Vec<u8>>> {
    let name = wide(path);
    let name = PCWSTR(name.as_ptr());
    let mut raw = std::ptr::null_mut();
    // SAFETY: this function keeps the terminated name and this output pointer
    // alive across both synchronous operations.
    let result = unsafe {
        if recovery {
            QueryRecoveryAgentsOnEncryptedFile(name, &mut raw)
        } else {
            QueryUsersOnEncryptedFile(name, &mut raw)
        }
    };
    status(if recovery { "查詢復原代理人" } else { "查詢授權" }, result)?;
    if raw.is_null() {
        return empty_list(recovery);
    }
    let list = List(raw);
    // SAFETY: the query succeeded and List releases its storage on every exit.
    unsafe { identities(&*list.0) }
}

impl Grants {
    pub(super) fn read(path: &Path) -> io::Result<Self> {
        let users = query(path, false)?;
        if users.is_empty() {
            return Err(refused());
        }
        let recovery = query(path, true)?;
        #[cfg(test)]
        let users = tests::simulate_change(users);
        Ok(Self { users, recovery })
    }

    fn same(&self, actual: &Self) -> io::Result<()> {
        if self == actual && !self.users.is_empty() {
            Ok(())
        } else {
            Err(refused())
        }
    }

    pub(super) fn verify(&self, original: &Path, pending: &Path, file: &File) -> io::Result<()> {
        self.same(&Self::read(original)?)?;
        require_name(pending, file)?;
        self.same(&Self::read(pending)?)?;
        require_name(pending, file)
    }

    pub(super) fn duplicate(&self, from: &Path, to: &Path, original: Stamp) -> io::Result<PendingFile> {
        let id = original.identity.ok_or_else(refused)?;
        let shield = Self::create_empty(from, to)?;
        self.acquire(from, to, id, &shield)
    }

    fn create_empty(from: &Path, to: &Path) -> io::Result<Descriptor> {
        let (src, dst) = (wide(from), wide(to));
        let shield = Descriptor::private()?;
        let security = shield.attributes();
        // SAFETY: both names are terminated and live. Only CREATE_NEW is
        // allowed. The target must not be open. Its security descriptor
        // is owned by shield through the entire call.
        let code = unsafe {
            DuplicateEncryptionInfoFile(
                PCWSTR(src.as_ptr()),
                PCWSTR(dst.as_ptr()),
                CREATE_NEW.0,
                FILE_ATTRIBUTE_NORMAL.0,
                Some(&security),
            )
        };
        status("複製授權", code)?;
        Ok(shield)
    }

    fn acquire(&self, from: &Path, to: &Path, id: (u64, [u8; 16]), shield: &Descriptor) -> io::Result<PendingFile> {
        // Do not truncate, follow a reparse point, or remove an unknown name
        // if another process interfered before we could acquire the handle.
        let mut options = OpenOptions::new();
        options
            .access_mode((FILE_GENERIC_READ | FILE_GENERIC_WRITE | WRITE_DAC | DELETE).0)
            // EFS queries may read this file. Holding DELETE throughout
            // also requires every incoming reader to share deletion.
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL).0)
            .security_qos_flags(SECURITY_IDENTIFICATION.0);
        let file = acquire_with_retry(|| options.open(to), std::thread::sleep)
            .and_then(regular)
            .map_err(not_acquired)?;
        // Only the one-use entry proves this is the file just created. From
        // then on every failure removes it; before that nothing is removed.
        shield.require(&file).map_err(|_| not_acquired(io::Error::other("無法核對 EFS 暫存檔的建立權限")))?;
        let pending = PendingFile::created(file);
        let file = &pending.file;
        let meta = file.metadata()?;
        let new = long_id(file).ok_or_else(refused)?;
        if !is_encrypted(&meta)
            || meta.len() != 0
            || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
            || id == new
            || id.0 != new.0
            || information(file)?.nNumberOfLinks != 1
        {
            return Err(refused());
        }
        self.verify(from, to, file)?;
        Ok(pending)
    }
}

#[cfg(test)]
pub(super) mod tests;
