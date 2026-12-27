//! Open an existing move target without following links or contacting a share.
use super::network::Drives;
use crate::files;
use std::fs::{File, OpenOptions};
use std::io;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;
use windows::Win32::Storage::FileSystem::*;

// Bound both the simultaneous directory handles and the work of opening prefixes.
const MAX_DEPTH: usize = 128;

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
        let dir = checked(name, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE, true)?;
        *self.parents.last_mut().ok_or(io::ErrorKind::InvalidInput)? = dir;
        Ok(())
    }

    /// Recheck this leaf under the very same directories, including just
    /// before a save. A redirect placed here later must never be followed.
    pub(crate) fn existing(&self) -> io::Result<File> {
        files::regular(checked(&self.path, FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_DELETE, false)?)
    }

    /// The same leaf without keeping anyone else from writing it.
    pub(crate) fn shared(&self) -> io::Result<File> {
        files::regular(checked(&self.path, FILE_GENERIC_READ, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, false)?)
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
    let mut pin = acquire(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES | access, FILE_SHARE_READ)?;
    if access.contains(DELETE) {
        pin.parent.prepare_rename()?;
    }
    Ok(pin)
}

pub(crate) fn pin(path: &Path) -> io::Result<Pinned> {
    // Attribute access alone does not participate in Windows share checks.
    // Request read access to exclude writers and renames, without reading data.
    acquire(path, FILE_READ_DATA | FILE_READ_ATTRIBUTES, FILE_SHARE_READ)
}

/// A comparison reader locks nobody out: it detects a change by checking the
/// identity, size and time before and after.
pub(super) fn open(path: &Path, read: bool) -> io::Result<File> {
    leaf(path, read, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
}

/// Watchers and reloads must not stop another program from updating the file.
pub(crate) fn shared(path: &Path, read: bool) -> io::Result<File> {
    leaf(path, read, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
}

// Only the pinned handoff retains the parent handles after opening the file.
fn leaf(path: &Path, read: bool, share: FILE_SHARE_MODE) -> io::Result<File> {
    let access = if read { FILE_GENERIC_READ } else { FILE_READ_ATTRIBUTES };
    Ok(acquire(path, access, share)?.file)
}

fn acquire(path: &Path, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE) -> io::Result<Pinned> {
    let parent = pin_parent(path)?;
    let file = files::regular(checked(&parent.path, access, share, false)?)?;
    Ok(Pinned { file, parent })
}

pub(crate) fn pin_parent(path: &Path) -> io::Result<Parent> {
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
    let device = Drives::default().local_device(name).ok_or(io::ErrorKind::PermissionDenied)?;
    let mut current = format!(r"\\?\GLOBALROOT{device}\");
    let mut parts = name[3..].split('\\'); // The protocol accepts only X:\ here.
    let leaf = parts.next_back().ok_or(io::ErrorKind::InvalidInput)?;

    // Hold every directory without write or delete sharing until the file
    // is open. Always inspect the last component itself, without a trailing slash.
    let pin_dir = |dir: &str| checked(dir, FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES, FILE_SHARE_READ, true);
    let mut parents = vec![pin_dir(&current)?];
    for part in parts {
        current.push_str(part);
        parents.push(pin_dir(&current)?);
        current.push('\\');
    }
    current.push_str(leaf);
    Ok(Parent { parents, path: current })
}

fn checked(name: &str, access: FILE_ACCESS_RIGHTS, share: FILE_SHARE_MODE, directory: bool) -> io::Result<File> {
    let mut flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_OPEN_NO_RECALL;
    if directory {
        flags |= FILE_FLAG_BACKUP_SEMANTICS;
    }
    let file = OpenOptions::new()
        .access_mode(access.0)
        .share_mode(share.0)
        .custom_flags(flags.0)
        .security_qos_flags(SECURITY_IDENTIFICATION.0)
        .open(name)?;
    let meta = file.metadata()?;
    let forbidden = FILE_ATTRIBUTE_REPARSE_POINT
        | FILE_ATTRIBUTE_OFFLINE
        | FILE_ATTRIBUTE_RECALL_ON_OPEN
        | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS;
    if meta.is_dir() != directory || meta.file_attributes() & forbidden.0 != 0 {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::{Read, Write};

    #[test]
    fn rejects_nonlocal_ambiguous_and_deep_paths_before_opening() {
        let deep = format!(r"C:\{}file", r"a\".repeat(MAX_DEPTH));
        for name in [r"\\host\share\file", r"\\?\C:\file", r"C:\", r"C:\a\..\b", r"C:\a:stream", "C:/a", "relative", &deep] {
            assert_eq!(open(Path::new(name), false).unwrap_err().kind(), io::ErrorKind::InvalidInput, "{name}");
        }
    }

    fn area() -> io::Result<std::path::PathBuf> {
        let project = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap();
        let area = project.join("target").join(format!("move-{}", files::unique()));
        fs::create_dir(&area)?;
        Ok(area)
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
        assert!(pin(&link.join("範例.txt")).is_err());
        for read in [false, true] {
            assert!(shared(&link.join("範例.txt"), read).is_err());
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
