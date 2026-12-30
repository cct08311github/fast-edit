//! Open a local file without following links or contacting a share.
use super::network::{local_disk_name, Drives};
use super::resolve::Walk;
use crate::files;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::time::Instant;
use windows::core::PWSTR;
use windows::Wdk::Foundation::OBJECT_ATTRIBUTES;
use windows::Wdk::Storage::FileSystem::{
    NtCreateFile, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_NO_RECALL, FILE_OPEN_REPARSE_POINT,
    FILE_SYNCHRONOUS_IO_NONALERT, NTCREATEFILE_CREATE_DISPOSITION, NTCREATEFILE_CREATE_OPTIONS,
};
use windows::Win32::Foundation::{
    RtlNtStatusToDosError, HANDLE, OBJ_CASE_INSENSITIVE, OBJ_DONT_REPARSE, STATUS_REPARSE_POINT_ENCOUNTERED, UNICODE_STRING,
};
use windows::Win32::Security::{SecurityIdentification, SECURITY_QUALITY_OF_SERVICE};
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::IO::IO_STATUS_BLOCK;

// Bound both the simultaneous directory handles and the work of opening prefixes.
const MAX_DEPTH: usize = 128;
// The bit of a reparse tag that says it stands for another name.
const SURROGATE: u32 = 0x2000_0000;

/// What may stand on a path. `Harmless` lets through reparse points that are
/// the file itself, as a cloud folder's are, and never one that names another.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Links {
    Refused,
    Harmless,
}

#[derive(Clone, Copy)]
enum Purpose {
    Pin,
    Observe,
}

/// A drive letter alone does not rule out a junction into another volume.
pub(crate) fn same_volume(path: &Path, resolved: &Path) -> bool {
    path.to_str()
        .and_then(|name| Drives::default().local_device(name))
        .is_some_and(|root| resolved.starts_with(root))
}

/// The UI keeps the whole chain until it accepts or discards the new name.
pub(crate) struct Pinned {
    file: File,
    parent: Parent,
}

/// A fixed chain of local directories for a destination that may not exist yet.
pub(crate) struct Parent {
    parents: Vec<File>,
    path: String,
    links: Links,
}

impl Parent {
    pub(crate) fn path(&self) -> &Path {
        Path::new(&self.path)
    }

    /// After a file in this directory is held against removal, let the
    /// kernel open the destination directory for adding a name. Take the
    /// second handle before dropping the first. Neither shares deletion,
    /// and a nonempty directory cannot be turned into a junction.
    pub(crate) fn prepare_rename(&mut self) -> io::Result<()> {
        let end = self.path.rfind('\\').ok_or(io::ErrorKind::InvalidInput)?;
        let name = &self.path[..end + usize::from(self.parents.len() == 1)];
        let dir = checked(Name::Fixed(name), FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE, true, self.links)?;
        *self.parents.last_mut().ok_or(io::ErrorKind::InvalidInput)? = dir;
        Ok(())
    }

    /// Recheck this leaf under the very same directories, including just
    /// before a save. A redirect placed here later must never be followed.
    pub(crate) fn existing(&self) -> io::Result<File> {
        self.leaf(FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE)
    }

    /// The same leaf without keeping anyone else from writing it.
    pub(crate) fn shared(&self) -> io::Result<File> {
        self.leaf(FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
    }

    /// Keeps this name on the file `seen` while `call` runs, for a system call
    /// that accepts only a name. What it returns counts only if the name still
    /// stands for that file and no other.
    pub(crate) fn while_held<T>(&self, seen: &File, call: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        let dir = self.parents.last().ok_or(io::ErrorKind::InvalidInput)?;
        let (_, part) = self.path.rsplit_once('\\').ok_or(io::ErrorKind::InvalidInput)?;
        let held = hold_at(Name::Child(dir, part), seen)?;
        for parent in &self.parents {
            inspect(parent, true, self.links)?;
        }
        let result = call();
        if names_another(&held)? {
            return Err(denied("重新導向點在開啟時已被換掉"));
        }
        result
    }

    fn observe(&self, read: bool) -> io::Result<File> {
        let access = if read { FILE_GENERIC_READ } else { FILE_READ_ATTRIBUTES };
        self.leaf(access, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
    }

    // Pinned reads and observers both resolve one child at a time.
    fn leaf(&self, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE) -> io::Result<File> {
        let dir = self.parents.last().ok_or(io::ErrorKind::InvalidInput)?;
        let (_, part) = self.path.rsplit_once('\\').ok_or(io::ErrorKind::InvalidInput)?;
        inspect(dir, true, self.links)?;
        let file = checked(Name::Child(dir, part), access, share, false, self.links)?;
        for parent in &self.parents {
            inspect(parent, true, self.links)?;
        }
        files::regular(file)
    }
}

impl Pinned {
    pub(crate) fn file(&self) -> &File {
        &self.file
    }

    /// The OS device path, valid only while all the parents remain pinned.
    pub(crate) fn path(&self) -> &Path {
        self.parent.path()
    }

    pub(super) fn count(&self) -> usize {
        self.parent.parents.len() + 1
    }
}

pub(crate) fn for_change(path: &Path, access: FILE_ACCESS_RIGHTS) -> io::Result<Pinned> {
    let mut pin = acquire(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES | access, FILE_SHARE_READ, Links::Refused)?;
    if access.contains(DELETE) {
        pin.parent.prepare_rename()?;
    }
    Ok(pin)
}

pub(crate) fn pin(path: &Path) -> io::Result<Pinned> {
    // Attribute access alone does not participate in Windows share checks.
    // Request read access to exclude writers and renames, without reading data.
    acquire(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES, FILE_SHARE_READ, Links::Refused)
}

/// Hold a move target and all its ancestors without denying unrelated
/// saves in the same directory. Pin the leaf first, then replace the last
/// directory handle without ever sharing deletion.
pub(super) fn pin_for_move(path: &Path) -> io::Result<Pinned> {
    let mut held = pin(path)?;
    held.parent.prepare_rename()?;
    Ok(held)
}

/// Comparisons allow file replacement during the read and detect a
/// change by checking the identity, size and time before and after.
pub(super) fn open(path: &Path, read: bool) -> io::Result<File> {
    leaf(path, read, Links::Refused)
}

/// Watchers and reloads share directory writes. Reading a provider's
/// placeholder still holds that leaf against replacement while reopening it.
pub(crate) fn shared(path: &Path, read: bool) -> io::Result<File> {
    leaf(path, read, Links::Harmless)
}

/// Check only the direct local volume. The placeholder is never opened.
pub(crate) fn root_available(path: &Path) -> bool {
    path.is_absolute() && path.ancestors().last().is_some_and(|root| {
        parents_of(&root.join("probe"), Links::Harmless, Purpose::Observe).is_ok()
    })
}

// Only the pinned handoff retains the parent handles after opening the file.
fn leaf(path: &Path, read: bool, links: Links) -> io::Result<File> {
    parents_of(path, links, Purpose::Observe)?.observe(read)
}

fn acquire(path: &Path, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE, links: Links) -> io::Result<Pinned> {
    let parent = parents_of(path, links, Purpose::Pin)?;
    let file = parent.leaf(access, share)?;
    Ok(Pinned { file, parent })
}

pub(crate) fn pin_parent(path: &Path) -> io::Result<Parent> {
    parents_of(path, Links::Refused, Purpose::Pin)
}

/// For saving what `shared` opened.
pub(crate) fn pin_for_save(path: &Path) -> io::Result<Parent> {
    parents_of(path, Links::Harmless, Purpose::Pin)
}

fn parents_of(path: &Path, links: Links, purpose: Purpose) -> io::Result<Parent> {
    let name = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
    if !fast_protocol::is_path_accepted(name)
        || name.starts_with('\\')
        || path.file_name().is_none()
        || name.matches('\\').count() > MAX_DEPTH
        || files::disk_path(path)?.as_os_str() != path.as_os_str()
    {
        return Err(io::ErrorKind::InvalidInput.into());
    }

    // Only the OS can supply the direct, numbered local device. Never resolve
    // the drive letter again between checking a parent and opening its child.
    let device = Drives::default()
        .local_device(name)
        .ok_or_else(|| denied("這個磁碟不是直接的本機磁碟"))?;
    let mut current = format!(r"\\?\GLOBALROOT{device}\");
    let mut parts = name[3..].split('\\'); // The protocol accepts only X:\ here.
    let leaf = parts.next_back().ok_or(io::ErrorKind::InvalidInput)?;

    // Attribute access alone doesn't participate in sharing checks.
    // Keep the right to list every parent, even when only observing.
    let share = match purpose {
        Purpose::Pin => FILE_SHARE_READ,
        Purpose::Observe => FILE_SHARE_READ | FILE_SHARE_WRITE,
    };
    let pin_dir = |dir: Name<'_>| {
        checked(dir, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, share, true, links).map_err(directory_error)
    };
    let mut parents = vec![pin_dir(Name::Fixed(&current))?];
    for part in parts {
        current.push_str(part);
        let name = Name::Child(parents.last().ok_or(io::ErrorKind::InvalidInput)?, part);
        let dir = pin_dir(name)?;
        parents.push(dir);
        current.push('\\');
    }
    current.push_str(leaf);
    Ok(Parent { parents, path: current, links })
}

fn denied(why: &str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

const DIRECTORY_ACCESS: &str = "無法安全確認上層資料夾，需具備列出資料夾和讀取屬性的權限";

fn directory_error(e: io::Error) -> io::Error {
    if e.raw_os_error() == Some(5) {
        io::Error::new(e.kind(), format!("{DIRECTORY_ACCESS}（{e}）"))
    } else {
        e
    }
}

fn open_as(name: &str, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE, flags: FILE_FLAGS_AND_ATTRIBUTES) -> io::Result<File> {
    OpenOptions::new()
        .access_mode(access.0)
        .share_mode(share.0)
        .custom_flags(flags.0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(name)
}

/// Whether this is a link, junction or mount point: a name for something else.
pub(crate) fn names_another(file: &File) -> io::Result<bool> {
    classify_name(file.metadata()?.file_attributes(), || tag(file))
}

fn classify_name(attributes: u32, query: impl FnOnce() -> io::Result<(u32, u32)>) -> io::Result<bool> {
    // A volume without reparse points need not implement the tag query.
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
        return Ok(false);
    }
    let (current, tag) = query()?;
    if current & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 || tag == 0 {
        return Err(denied("無法確認重新導向點的種類"));
    }
    Ok(tag & SURROGATE != 0)
}

fn tag(file: &File) -> io::Result<(u32, u32)> {
    let mut info = FILE_ATTRIBUTE_TAG_INFO::default();
    // SAFETY: the handle is open and the buffer is of the size passed.
    unsafe {
        GetFileInformationByHandleEx(
            HANDLE(file.as_raw_handle()),
            FileAttributeTagInfo,
            (&raw mut info).cast(),
            size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
        )
    }?;
    Ok((info.FileAttributes, info.ReparseTag))
}

// A device root or a name under pinned directories may be
// opened as a whole. Otherwise the name is ONE validated component and
// every open, including the second open of a placeholder, is relative
// to the same directory handle. The kernel refuses intermediate links.
#[derive(Clone, Copy)]
enum Name<'a> {
    Fixed(&'a str),
    Child(&'a File, &'a str),
}

impl Name<'_> {
    fn probe(self, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE, directory: bool, strict: bool) -> io::Result<File> {
        match self {
            Self::Fixed(name) => {
                let mut flags = FILE_FLAG_OPEN_REPARSE_POINT;
                if directory {
                    flags |= FILE_FLAG_BACKUP_SEMANTICS;
                }
                if strict {
                    flags |= FILE_FLAG_OPEN_NO_RECALL;
                }
                open_as(name, access, share, flags)
            }
            Self::Child(parent, part) => {
                // FILE_DIRECTORY_FILE restricts the other create options
                // and can reject NO_RECALL. Keep the reparse and recall
                // policy, then require a directory in inspect() before
                // using this handle as the root of the next open.
                let mut options = FILE_OPEN_REPARSE_POINT;
                if !directory {
                    options |= FILE_NON_DIRECTORY_FILE;
                }
                if strict {
                    options |= FILE_OPEN_NO_RECALL;
                }
                let wide: Vec<_> = part.encode_utf16().collect();
                nt_open_with(Some(parent), &wide, access, share, FILE_OPEN, options)
            }
        }
    }

    fn unlinked(self, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE) -> io::Result<File> {
        match self {
            Self::Fixed(name) => open_unlinked(name, access, share),
            Self::Child(parent, part) => {
                let wide: Vec<_> = part.encode_utf16().collect();
                nt_open(Some(parent), &wide, access, share, FILE_OPEN)
            }
        }
    }
}

fn inspect(file: &File, directory: bool, links: Links) -> io::Result<bool> {
    let meta = file.metadata()?;
    let attributes = meta.file_attributes();
    let recall = FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_OPEN | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    let reparse = attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0;
    if links == Links::Refused && (reparse || attributes & recall.0 != 0) {
        return Err(denied("路徑上有重新導向點或需要下載的檔案"));
    }
    if classify_name(attributes, || tag(file))? {
        return Err(denied("路徑上有連接點或符號連結"));
    }
    // A directory junction can report is_dir() == false. State the
    // redirection refusal above before checking the remaining types.
    if meta.is_dir() != directory {
        return Err(denied("路徑上的資料夾或檔案種類不符"));
    }
    Ok(reparse)
}

fn checked(name: Name<'_>, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE, directory: bool, links: Links) -> io::Result<File> {
    let file = name.probe(access, share, directory, links == Links::Refused)?;
    let reparse = inspect(&file, directory, links)?;
    // Asking about it needs no second open: this handle is the file itself.
    if !reparse || directory || !access.contains(FILE_READ_DATA) {
        return Ok(file);
    }
    // Read through it, and make sure that led to the very same file on a disk here.
    // Writers are let in, so this second open has the system refuse any link.
    let held = hold_at(name, &file)?;
    let through = name.unlinked(access, share)?;
    if files::Stamp::of(&through)?.id != files::Stamp::of(&file)?.id || !local_disk_name(&files::real_path(&through)?) || names_another(&held)? {
        return Err(denied("無法確認重新導向點指向的是同一個檔案"));
    }
    Ok(through)
}

/// Opens a file by its device name. A reparse point that the file system or its
/// filters do not serve themselves, any link included, fails the open.
fn open_unlinked(name: &str, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE) -> io::Result<File> {
    let device_name = name.strip_prefix(r"\\?\GLOBALROOT").filter(|n| n.starts_with(r"\Device\"));
    let wide: Vec<u16> = device_name.ok_or(io::ErrorKind::InvalidInput)?.encode_utf16().collect();
    nt_open(None, &wide, access, share, FILE_OPEN)
}

/// `NtCreateFile` for a file or one of its streams, refusing links as above.
/// With a root handle, open one child of the directory or one named
/// stream of the file, always relative to that handle.
pub(crate) fn nt_open(
    root: Option<&File>,
    name: &[u16],
    access: FILE_ACCESS_RIGHTS,
    share: FILE_SHARE_MODE,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
) -> io::Result<File> {
    nt_open_with(root, name, access, share, disposition, FILE_NON_DIRECTORY_FILE)
}

fn nt_open_with(
    root: Option<&File>,
    name: &[u16],
    access: FILE_ACCESS_RIGHTS,
    share: FILE_SHARE_MODE,
    disposition: NTCREATEFILE_CREATE_DISPOSITION,
    options: NTCREATEFILE_CREATE_OPTIONS,
) -> io::Result<File> {
    let mut wide = name.to_vec();
    let length = u16::try_from(wide.len() * 2).map_err(|_| io::ErrorKind::InvalidInput)?;
    let text = UNICODE_STRING { Length: length, MaximumLength: length, Buffer: PWSTR(wide.as_mut_ptr()) };
    // The same service quality as `open_as` asks for.
    let quality = SECURITY_QUALITY_OF_SERVICE {
        Length: size_of::<SECURITY_QUALITY_OF_SERVICE>() as u32,
        ImpersonationLevel: SecurityIdentification,
        ContextTrackingMode: 0, // static
        EffectiveOnly: false,
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: root.map_or_else(HANDLE::default, |f| HANDLE(f.as_raw_handle())),
        ObjectName: &text,
        Attributes: OBJ_CASE_INSENSITIVE | OBJ_DONT_REPARSE,
        SecurityQualityOfService: &quality,
        ..Default::default()
    };
    let mut handle = HANDLE::default();
    let mut done = IO_STATUS_BLOCK::default();
    // SAFETY: the name, its buffer, the attributes, the borrowed root handle and
    // the outputs outlive this synchronous call, and both lengths are those of
    // what they describe.
    let status = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            &mut done,
            None,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            share,
            disposition,
            options | FILE_SYNCHRONOUS_IO_NONALERT,
            None,
            0,
        )
    };
    if status == STATUS_REPARSE_POINT_ENCOUNTERED {
        return Err(denied("重新導向點在開啟時已被換掉"));
    }
    if status.is_err() {
        // SAFETY: it only translates the number.
        return Err(io::Error::from_raw_os_error(unsafe { RtlNtStatusToDosError(status) } as i32));
    }
    // SAFETY: the call succeeded, so this is a new handle that nothing else owns.
    Ok(unsafe { File::from_raw_handle(handle.0) })
}

/// Holds a redirected file under its name, without following it, so that it can be
/// neither removed nor renamed away while it is opened again by that name. Others
/// go on writing it. Whoever is removing or renaming it makes this fail.
#[cfg(test)]
fn hold(name: &str, seen: &File) -> io::Result<File> {
    hold_at(Name::Fixed(name), seen)
}

fn hold_at(name: Name<'_>, seen: &File) -> io::Result<File> {
    let access = FILE_READ_DATA | FILE_READ_ATTRIBUTES;
    let held = name.probe(access, FILE_SHARE_READ | FILE_SHARE_WRITE, false, false).map_err(|e| {
        // A sharing violation.
        if e.raw_os_error() == Some(32) { denied("另一個程式正在刪除、改名或獨占這個檔案，無法安全確認重新導向點") } else { e }
    })?;
    if files::Stamp::of(&held)?.id != files::Stamp::of(seen)?.id || names_another(&held)? {
        return Err(denied("重新導向點在開啟時已被換掉"));
    }
    Ok(held)
}

/// Looks at each part of a direct local path without following it.
/// Gives up at `until`, between parts: one open that hangs cannot be cut short.
pub(super) fn walk(path: &str, drives: &mut Drives, until: Instant) -> Walk {
    let (Some(device), Some(below)) = (drives.local_device(path), path.get(3..)) else {
        return Walk::Unsure("無法確認磁碟位置");
    };
    if path.matches('\\').count() > MAX_DEPTH {
        return Walk::Unsure("路徑層數過多");
    }
    let mut current = format!(r"\\?\GLOBALROOT{device}\");
    // Held so that a part already looked at cannot be swapped for a link.
    let mut held = Vec::new();
    let mut end = 2;
    let mut parts = below.split('\\').peekable();
    while let Some(part) = parts.next() {
        if Instant::now() >= until {
            return Walk::Unsure("檢查路徑逾時");
        }
        current.push_str(part);
        end += 1 + part.len();
        let list = if parts.peek().is_some() { FILE_LIST_DIRECTORY } else { FILE_ACCESS_RIGHTS(0) };
        let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_NO_RECALL;
        let file = match open_as(&current, list | FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE, flags) {
            Ok(file) => file,
            // The open that follows says so.
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Walk::Direct,
            Err(e) if list == FILE_LIST_DIRECTORY && e.raw_os_error() == Some(5) => return Walk::Unsure(DIRECTORY_ACCESS),
            Err(_) => return Walk::Unsure("無法檢查路徑上的資料夾"),
        };
        match names_another(&file) {
            Ok(false) => {}
            Ok(true) => {
                let target = super::reparse::read(&file);
                return target.map_or(Walk::Unsure("無法讀出連結目標"), |target| Walk::Link { end, target });
            }
            Err(_) => return Walk::Unsure("無法檢查路徑上的資料夾"),
        }
        held.push(file);
        current.push('\\');
    }
    Walk::Direct
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::Area;
    use std::fs;
    use std::io::{Read, Write};
    use windows::core::{w, GUID, HSTRING};
    use windows::Wdk::Storage::FileSystem::RtlSetThreadPlaceholderCompatibilityMode;
    use windows::Win32::Storage::CloudFilters::*;

    fn soon() -> Instant {
        Instant::now() + std::time::Duration::from_secs(30)
    }

    #[test]
    fn a_walk_that_is_out_of_time_tells_nothing() {
        let late = walk(r"C:\Windows", &mut Drives::default(), Instant::now());
        assert!(matches!(late, Walk::Unsure(_)));
    }

    #[test]
    fn an_observer_checks_each_childs_type_including_no_recall_opens() -> io::Result<()> {
        let root = Area::new();
        let folder = root.0.join("inner");
        fs::create_dir(&folder)?;
        fs::write(folder.join("file"), b"ok")?;
        let access = FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let dir = open_as(&device_name(&root.0), access, share, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)?;
        for links in [Links::Refused, Links::Harmless] {
            let child = Name::Child(&dir, "inner");
            let next = checked(child, access, share, true, links)?;
            assert!(next.metadata()?.is_dir());
            assert!(checked(child, FILE_READ_ATTRIBUTES, share, false, links).is_err());
            let name = Name::Child(&next, "file");
            assert_eq!(checked(name, access, share, true, links).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            let mut bytes = Vec::new();
            checked(name, FILE_GENERIC_READ, share, false, links)?.read_to_end(&mut bytes)?;
            assert_eq!(bytes, b"ok");
        }
        Ok(())
    }

    #[test]
    fn a_plain_file_needs_no_tag_but_an_unreadable_reparse_point_stays_unknown() {
        let reparse = FILE_ATTRIBUTE_REPARSE_POINT.0;
        let unsupported = || Err(io::Error::from_raw_os_error(87));
        for attributes in [FILE_ATTRIBUTE_NORMAL.0, FILE_ATTRIBUTE_DIRECTORY.0] {
            assert!(!classify_name(attributes, unsupported).unwrap());
            assert_eq!(classify_name(attributes | reparse, unsupported).unwrap_err().raw_os_error(), Some(87));
        }
        assert!(classify_name(reparse, || Ok((0, SURROGATE))).is_err());
        assert!(classify_name(reparse, || Ok((reparse, 0))).is_err());
        assert!(classify_name(reparse, || Ok((reparse, 0xa000_000c))).unwrap());
        assert!(!classify_name(reparse, || Ok((reparse, 0x9000_001a))).unwrap());
    }

    #[test]
    fn readers_allow_a_replacement_while_still_holding_the_directories() -> io::Result<()> {
        let root = Area::new();
        let dir = root.0.join("folder");
        fs::create_dir(&dir)?;
        let path = dir.join("file");
        let replacement = dir.join("replacement");
        for links in [Links::Refused, Links::Harmless] {
            for read in [false, true] {
                fs::write(&path, b"old")?;
                fs::write(&replacement, b"new contents")?;
                let expected = files::Stamp::of_path(&replacement)?;
                let parent = parents_of(&path, links, Purpose::Observe)?;
                assert!(fs::rename(&dir, root.0.join("moved")).is_err());
                std::thread::scope(|s| s.spawn(|| fs::rename(&replacement, &path)).join().unwrap())?;
                let mut file = parent.observe(read)?;
                let actual = files::Stamp::of(&file)?;
                assert!(expected.identity.is_some());
                assert_eq!((actual.identity, actual.len), (expected.identity, expected.len));
                let mut data = Vec::new();
                assert_eq!(file.read_to_end(&mut data).is_ok(), read);
                if read {
                    assert_eq!(data, b"new contents");
                }
            }
        }
        Ok(())
    }

    #[test]
    fn an_observer_does_not_follow_a_junction_in_a_held_directory() -> io::Result<()> {
        let root = Area::new();
        let real = root.0.join("real");
        let link = root.0.join("junction");
        fs::create_dir(&real)?;
        let path = real.join("file");
        fs::write(&path, b"original")?;
        files::tests::junction(&link, &real);
        let _busy = OpenOptions::new().read(true).share_mode(FILE_SHARE_NONE.0).open(&path)?;
        for links in [Links::Refused, Links::Harmless] {
            let mut parent = parents_of(&path, links, Purpose::Observe)?;
            // Model the last directory acquiring a junction tag after
            // the initial check. The target would fail with a sharing
            // violation if the observer reached it.
            *parent.parents.last_mut().unwrap() = open_as(
                &device_name(&link),
                FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            )?;
            for read in [false, true] {
                assert_eq!(parent.observe(read).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
            }
            // Also cover a change just after the last metadata check:
            // the relative open itself must not reach the busy target.
            let child = Name::Child(parent.parents.last().unwrap(), "file");
            let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
            let error = child.probe(FILE_GENERIC_READ, share, false, links == Links::Refused).unwrap_err();
            assert_ne!(error.raw_os_error(), Some(32));
        }
        Ok(())
    }

    #[test]
    fn only_a_directory_access_denial_explains_the_list_permission() {
        let error = directory_error(io::Error::from_raw_os_error(5));
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(error.to_string().contains("列出資料夾"));
        for code in [2, 32, 53] {
            assert_eq!(directory_error(io::Error::from_raw_os_error(code)).raw_os_error(), Some(code));
        }
        assert_eq!(directory_error(denied("link")).to_string(), "link");
    }

    #[test]
    fn a_held_leaf_cannot_be_exchanged_and_one_being_removed_or_exchanged_is_refused() -> io::Result<()> {
        let root = area()?;
        let (path, other) = (root.join("file"), root.join("other"));
        File::create_new(&path)?.write_all(b"sample")?;
        let name = path.to_str().unwrap();
        let seen = File::open(&path)?;
        let held = hold(name, &seen)?;
        assert!(fs::rename(&path, &other).is_err());
        assert!(fs::remove_file(&path).is_err());
        // Writers are not held off.
        OpenOptions::new().write(true).open(&path)?.write_all(b"sample")?;
        // Reading it again, as the check that follows does, is not in the way.
        assert_eq!(fs::read(&path)?, b"sample");
        drop(held);

        let writer = OpenOptions::new().write(true).open(&path)?;
        drop(hold(name, &seen)?);
        drop(writer);
        // As a rename or a removal that is under way holds it.
        let remover = OpenOptions::new().access_mode(DELETE.0).open(&path)?;
        assert!(hold(name, &seen).is_err());
        drop(remover);
        fs::rename(&path, &other)?;
        File::create_new(&path)?;
        assert!(hold(name, &seen).is_err());
        drop(seen);
        fs::remove_file(path)?;
        fs::remove_file(other)?;
        fs::remove_dir(root)
    }

    #[test]
    fn a_name_stays_on_its_file_while_a_call_by_name_runs() -> io::Result<()> {
        let root = area()?;
        let (path, other) = (root.join("file"), root.join("other"));
        File::create_new(&path)?.write_all(b"sample")?;
        File::create_new(&other)?;
        let pin = pin_for_save(&path)?;
        let seen = pin.shared()?;
        pin.while_held(&seen, || {
            // The pin on the folder refuses a rename too, so only the removal
            // shows what the hold on the file adds.
            assert!(fs::rename(&path, root.join("renamed")).is_err());
            assert!(fs::remove_file(&path).is_err());
            Ok(())
        })?;
        fs::remove_file(&path)?;
        // Another file under the name: the call is not made.
        let refused = || pin.while_held(&seen, || -> io::Result<()> { panic!("the call was made") });
        File::create_new(&path)?;
        assert!(refused().is_err());
        fs::remove_file(&path)?;
        drop((seen, pin));
        fs::remove_file(other)?;
        fs::remove_dir(root)
    }

    fn require_file_link(target: &Path, link: &Path) -> io::Result<()> {
        std::os::windows::fs::symlink_file(target, link).map_err(|e| {
            if e.raw_os_error() == Some(1314) {
                denied("此測試需要 Windows 建立檔案符號連結的權限或開發人員模式")
            } else {
                e
            }
        })
    }

    #[test]
    fn a_call_by_name_rejects_a_replaced_file_requires_symlink_privilege() -> io::Result<()> {
        let root = Area::new();
        let (path, other) = (root.0.join("file"), root.0.join("other"));
        fs::write(&path, b"initial")?;
        fs::write(&other, b"other")?;
        let pin = pin_for_save(&path)?;
        let seen = pin.shared()?;
        fs::remove_file(&path)?;
        require_file_link(&other, &path)?;
        assert!(pin.while_held(&seen, || -> io::Result<()> { panic!("the call was made") }).is_err());
        Ok(())
    }

    #[test]
    fn rejects_nonlocal_ambiguous_and_deep_paths_before_opening() {
        let deep = format!(r"C:\{}file", r"a\".repeat(MAX_DEPTH));
        for name in [r"\\host\share\file", r"\\?\C:\file", r"C:\", r"C:\a\..\b", r"C:\a:stream", "C:/a", "relative", &deep] {
            assert_eq!(open(Path::new(name), false).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
        }
    }

    /// Makes the file a reparse point of a kind that names nothing else and that
    /// no driver here answers for. Needs no privilege.
    fn redirect(path: &Path) -> io::Result<()> {
        use windows::Win32::System::IO::DeviceIoControl;
        const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
        // REPARSE_GUID_DATA_BUFFER: tag (not Microsoft's, no surrogate bit), data
        // length, reserved, GUID, data.
        let mut data = Vec::new();
        data.extend(0x0000_0FE0u32.to_le_bytes());
        data.extend(4u16.to_le_bytes());
        data.extend(0u16.to_le_bytes());
        data.extend([0x5A; 16]);
        data.extend([0; 4]);
        let file = OpenOptions::new().write(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path)?;
        let mut returned = 0;
        // SAFETY: the handle is open for writing and the buffers outlive the call.
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_SET_REPARSE_POINT,
                Some(data.as_ptr().cast()),
                data.len() as u32,
                None,
                0,
                Some(&mut returned),
                None,
            )
        }?;
        Ok(())
    }

    #[test]
    fn watching_a_redirected_file_neither_fails_for_its_writers_nor_holds_them_off() -> io::Result<()> {
        let root = area()?;
        let (path, other) = (root.join("file"), root.join("other"));
        File::create_new(&path)?.write_all(b"sample")?;
        redirect(&path)?;
        // No driver follows this tag, so programs write to the point itself.
        let write = || OpenOptions::new().write(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&path);
        let writer = write()?;
        let seen = shared(&path, false)?;
        assert_eq!(files::Stamp::probe(&path, true)?, files::Stamp::of(&seen)?);
        assert_eq!(seen.metadata()?.len(), 6);
        drop(writer);
        // While it is being looked at, others write and rename it.
        write()?.write_all(b"SAMPLE")?;
        fs::rename(&path, &other)?;
        fs::rename(&other, &path)?;
        // Its bytes cannot be had without the driver, but holding it works
        // with a writer there.
        assert!(shared(&path, true).is_err());
        let writer = write()?;
        drop(hold(path.to_str().unwrap(), &seen)?);
        drop(writer);
        drop(seen);
        fs::remove_file(path)?;
        fs::remove_dir(root)
    }

    fn area() -> io::Result<std::path::PathBuf> {
        let area = crate::session::tests::test_root().join(format!("move-{}", files::unique()));
        fs::create_dir(&area)?;
        Ok(area)
    }

    /// The device name of a path, as `parents_of` builds it.
    fn device_name(path: &Path) -> String {
        let name = path.to_str().unwrap();
        format!(r"\\?\GLOBALROOT{}{}", Drives::default().local_device(name).unwrap(), &name[2..])
    }

    #[test]
    fn an_unlinked_open_reads_a_file_and_fails_at_any_link() -> io::Result<()> {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let root = area()?;
        let dir = root.join("original");
        fs::create_dir(&dir)?;
        let path = dir.join("file");
        File::create_new(&path)?.write_all(b"sample")?;
        let open = |path: &Path| open_unlinked(&device_name(path), FILE_GENERIC_READ, share);
        let mut bytes = Vec::new();
        open(&path)?.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"sample");
        // Without the right to wait asked for, and by another spelling.
        open_unlinked(&device_name(&dir.join("FILE")), FILE_READ_DATA, share)?.read_exact(&mut [0])?;
        assert_eq!(open(&dir.join("missing")).unwrap_err().kind(), io::ErrorKind::NotFound);
        let win32 = path.to_str().unwrap();
        assert_eq!(open_unlinked(win32, FILE_GENERIC_READ, share).unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let junction = root.join("junction");
        files::tests::junction(&junction, &dir);
        // Nobody else can open the target now, so an open that reached it would
        // be a sharing violation.
        let busy = OpenOptions::new().read(true).share_mode(FILE_SHARE_NONE.0).open(&path)?;
        assert_eq!(open(&path).unwrap_err().raw_os_error(), Some(32));
        let error = open(&junction.join("file")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        // A junction as the last part.
        assert!(open(&junction).is_err());
        drop(busy);
        fs::remove_dir(junction)?;
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        fs::remove_dir(root)
    }

    #[test]
    fn an_unlinked_open_rejects_a_file_link_requires_symlink_privilege() -> io::Result<()> {
        let root = Area::new();
        let (path, link) = (root.0.join("file"), root.0.join("link"));
        fs::write(&path, b"sample")?;
        require_file_link(&path, &link)?;
        let _busy = OpenOptions::new().read(true).share_mode(FILE_SHARE_NONE.0).open(&path)?;
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
        let error = open_unlinked(&device_name(&link), FILE_GENERIC_READ, share).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{error}");
        Ok(())
    }

    /// A folder registered with the cloud filter, as a sync client's is.
    struct SyncRoot(HSTRING);

    impl SyncRoot {
        fn new(path: &Path) -> SyncRoot {
            let name = HSTRING::from(path.as_os_str());
            let identity = b"test";
            let registration = CF_SYNC_REGISTRATION {
                StructSize: size_of::<CF_SYNC_REGISTRATION>() as u32,
                ProviderName: w!("FastEditTest"),
                ProviderVersion: w!("1"),
                SyncRootIdentity: identity.as_ptr().cast(),
                SyncRootIdentityLength: identity.len() as u32,
                ProviderId: GUID::from_u128(0x6f1c2a7e_3b0d_4a55_9c1e_5d2f8a4b7c90),
                ..Default::default()
            };
            // No provider connects, so nothing may be left to be fetched.
            let policies = CF_SYNC_POLICIES {
                StructSize: size_of::<CF_SYNC_POLICIES>() as u32,
                Hydration: CF_HYDRATION_POLICY { Primary: CF_HYDRATION_POLICY_FULL, Modifier: CF_HYDRATION_POLICY_MODIFIER_NONE },
                Population: CF_POPULATION_POLICY { Primary: CF_POPULATION_POLICY_ALWAYS_FULL, Modifier: CF_POPULATION_POLICY_MODIFIER_NONE },
                InSync: CF_INSYNC_POLICY_NONE,
                HardLink: CF_HARDLINK_POLICY_NONE,
                PlaceholderManagement: CF_PLACEHOLDER_MANAGEMENT_POLICY_DEFAULT,
            };
            // SAFETY: the name and the structures with what they point at outlive the call.
            unsafe { CfRegisterSyncRoot(&name, &registration, &policies, CF_REGISTER_FLAG_DISABLE_ON_DEMAND_POPULATION_ON_ROOT) }
                .expect("CfRegisterSyncRoot failed");
            SyncRoot(name)
        }

        fn unregister(&self) -> windows::core::Result<()> {
            // SAFETY: the name is a valid string.
            unsafe { CfUnregisterSyncRoot(&self.0) }
        }
    }

    impl Drop for SyncRoot {
        /// For a test that failed; one that passed has already done it.
        fn drop(&mut self) {
            let _ = self.unregister();
        }
    }

    /// Lets this thread see placeholders as the reparse points they are.
    struct Exposed(i8);

    impl Exposed {
        fn new() -> Exposed {
            const PHCM_EXPOSE_PLACEHOLDERS: i8 = 2;
            // SAFETY: it only changes how this thread is shown placeholders.
            let before = unsafe { RtlSetThreadPlaceholderCompatibilityMode(PHCM_EXPOSE_PLACEHOLDERS) };
            assert!(before >= 0, "RtlSetThreadPlaceholderCompatibilityMode failed: {before}");
            Exposed(before)
        }
    }

    impl Drop for Exposed {
        fn drop(&mut self) {
            // SAFETY: as above, putting back what was there.
            unsafe { RtlSetThreadPlaceholderCompatibilityMode(self.0) };
        }
    }

    /// Turns a file or folder into a placeholder whose content stays here, and
    /// makes sure that it then shows as a reparse point that names nothing else.
    fn to_placeholder(path: &Path) -> io::Result<()> {
        let access = (FILE_GENERIC_READ | FILE_GENERIC_WRITE).0;
        let file = OpenOptions::new().access_mode(access).custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0).open(path)?;
        // SAFETY: the handle is open for writing for the whole call.
        unsafe { CfConvertToPlaceholder(HANDLE(file.as_raw_handle()), None, 0, CF_CONVERT_FLAG_MARK_IN_SYNC, None, None) }
            .unwrap_or_else(|e| panic!("CfConvertToPlaceholder {}: {e}", path.display()));
        drop(file);
        let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
        let seen = open_as(path.to_str().unwrap(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ, flags)?;
        let attributes = seen.metadata()?.file_attributes();
        assert!(
            attributes & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0,
            "not seen as a reparse point, so nothing is tested: {} has attributes {attributes:#x}",
            path.display()
        );
        assert!(!names_another(&seen)?);
        Ok(())
    }

    #[test]
    fn a_downloaded_cloud_file_is_still_read() -> io::Result<()> {
        let _mode = Exposed::new();
        let root = area()?;
        let sync = SyncRoot::new(&root);
        let dir = root.join("folder");
        fs::create_dir(&dir)?;
        let path = dir.join("file");
        File::create_new(&path)?.write_all(b"sample")?;
        let mut mark = path.clone().into_os_string();
        mark.push(":mark");
        fs::write(&mark, "stream")?;
        to_placeholder(&path)?;
        to_placeholder(&dir)?;

        let read = |how: &str, file: io::Result<File>| {
            let mut bytes = Vec::new();
            file.and_then(|mut file| file.read_to_end(&mut bytes)).unwrap_or_else(|e| panic!("{how}: {e}"));
            assert_eq!(bytes, b"sample", "{how}");
        };
        read("shared", shared(&path, true));
        let parent = pin_for_save(&path)?;
        read("Parent::shared", parent.shared());
        read("Parent::existing", parent.existing());
        // Its streams are listed and read through that handle, and a save keeps them.
        let copy = root.join("copy");
        files::copy_held_streams(&parent.shared()?, &File::create_new(&copy)?)?;
        let mut copied = copy.clone().into_os_string();
        copied.push(":mark");
        assert_eq!(fs::read(&copied)?, b"stream");
        drop(parent);
        let text = fastedit_core::Source::from_bytes(b"saved".to_vec(), fastedit_core::Enc::Utf8);
        let text = fastedit_core::Snapshot::from_source(text, fastedit_core::Enc::Utf8);
        assert!(files::save_local(&text, &path, None, false).is_ok(), "the cloud file could not be saved");
        assert_eq!(fs::read(&path)?, b"saved");
        assert_eq!(fs::read(&mark)?, b"stream");
        fs::remove_file(copy)?;

        sync.unregister().expect("CfUnregisterSyncRoot failed");
        drop(sync);
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        fs::remove_dir(root)
    }

    #[test]
    fn pinned_reads_use_the_held_directory_and_the_leaf_name() -> io::Result<()> {
        let root = Area::new();
        let dir = root.0.join("parent").join("child");
        fs::create_dir_all(&dir)?;
        let path = dir.join("sample");
        fs::write(&path, b"sample")?;
        let expected = files::Stamp::of_path(&path)?.id;
        for links in [Links::Refused, Links::Harmless] {
            let mut parent = parents_of(&path, links, Purpose::Pin)?;
            // Never resolve this unrelated prefix in place of the held directory.
            parent.path = r"unused\sample".into();
            for file in [parent.existing()?, parent.shared()?] {
                assert_eq!(files::Stamp::of(&file)?.id, expected);
            }
        }
        Ok(())
    }

    #[test]
    fn a_pin_holds_the_file_and_parents_but_shared_opens_allow_updates() -> io::Result<()> {
        let root = area()?;
        let dir = root.join("original");
        fs::create_dir(&dir)?;
        let path = dir.join("file");
        File::create_new(&path)?.write_all(b"sample")?;
        let held = pin(&path)?;
        assert_eq!(held.count(), path.components().count() - 1); // drive and root share one handle
        assert_eq!(held.file().metadata()?.len(), 6);
        assert!(fs::rename(&path, dir.join("other")).is_err());
        assert!(fs::rename(&dir, root.join("other")).is_err());
        assert!(OpenOptions::new().write(true).open(&path).is_err());
        drop(held);

        for read in [false, true] {
            let mut file = shared(&path, read)?;
            assert_eq!(file.read_exact(&mut [0]).is_ok(), read);
            OpenOptions::new().write(true).open(&path)?.write_all(b"sample")?;
            fs::rename(&path, dir.join("other"))?;
            fs::rename(dir.join("other"), &path)?;
        }
        fs::rename(&dir, root.join("other"))?;
        fs::rename(root.join("other"), &dir)?;

        let busy = OpenOptions::new().write(true).share_mode(FILE_SHARE_NONE.0).open(&path)?;
        assert!(pin(&path).is_err());
        assert!(open(&path, true).is_err());
        assert!(shared(&path, true).is_err());
        drop(busy);
        assert_eq!(fs::read(&path)?, b"sample");
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        fs::remove_dir(root)
    }

    #[test]
    fn reads_only_as_requested_and_never_follows_a_junction_or_creates_parents() -> io::Result<()> {
        let area = area()?;
        let dir = area.join("existing");
        fs::create_dir(&dir)?;
        let path = dir.join("範例.txt");
        File::create_new(&path)?.write_all(b"sample")?;
        let mut info = open(&path, false)?;
        assert_eq!(info.metadata()?.len(), 6);
        assert!(info.read_exact(&mut [0]).is_err());
        drop(info);
        let mut file = open(&path, true)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        assert_eq!(bytes, b"sample");
        // Other programs go on writing and renaming while it is compared.
        OpenOptions::new().write(true).open(&path)?;
        fs::rename(&path, dir.join("other"))?;
        fs::rename(dir.join("other"), &path)?;
        drop(file);

        let link = area.join("link");
        files::tests::junction(&link, &dir);
        // A junction is read, not followed, and the open itself still refuses it.
        let through = link.join("範例.txt");
        let through = through.to_str().unwrap();
        match walk(through, &mut Drives::default(), soon()) {
            Walk::Link { end, target } => {
                assert_eq!(&through[..end], link.to_str().unwrap());
                assert!(target.trim_end_matches('\\').ends_with("existing"), "{target}");
            }
            _ => panic!("the junction was not seen"),
        }
        assert!(matches!(walk(path.to_str().unwrap(), &mut Drives::default(), soon()), Walk::Direct));
        let found = super::super::resolve::resolve(through, &mut Drives::default(), |p, d| walk(p, d, soon()), super::super::network::volume_letter);
        assert_eq!(found, super::super::resolve::Resolved::Local(path.to_str().unwrap().into()));
        let through = &link.join("範例.txt");
        let refused = pin(through).err().unwrap();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(refused.to_string(), "路徑上有重新導向點或需要下載的檔案");
        for read in [false, true] {
            let harmless = shared(through, read).unwrap_err();
            assert_eq!(harmless.kind(), io::ErrorKind::PermissionDenied);
            assert_eq!(harmless.to_string(), "路徑上有連接點或符號連結");
            assert!(open(&dir, read).is_err());
            assert!(open(&link.join("範例.txt"), read).is_err());
            assert!(open(&area.join(r"missing\file"), read).is_err());
            assert!(open(&dir.join("missing"), read).is_err());
        }
        fs::remove_dir(link)?;
        fs::remove_file(path)?;
        fs::remove_dir(dir)?;
        fs::remove_dir(area)
    }
}
