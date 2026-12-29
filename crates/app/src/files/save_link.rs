//! A normal save may go through an existing file symlink. Remember the
//! names the person used as well as the file that will actually be replaced.
use super::*;
use std::os::windows::fs::FileTypeExt;

#[derive(PartialEq)]
pub(super) struct Link {
    name: PathBuf,
    stamp: Stamp,
    target: String,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidInput,
        "無法確認連結的目的檔，請另存新檔",
    )
}

fn read(name: &Path) -> Result<Link, SaveError> {
    let file = match attribute_options()
        .custom_flags((FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS).0)
        .open(name)
    {
        Err(e) if is_missing(&e) => return Err(SaveError::Changed),
        result => result?,
    };
    if !disk_handle(&file) || !file.metadata()?.file_type().is_symlink_file() {
        return Err(SaveError::Changed);
    }
    let stamp = Stamp::of(&file)?;
    replacement_identity(stamp)?;
    let target = crate::instance::link_target(&file).ok_or_else(invalid)?;
    Ok(Link {
        name: name.into(),
        stamp,
        target,
    })
}

pub(super) fn resolve(path: &mut PathBuf) -> Result<Vec<Link>, SaveError> {
    let mut links = Vec::new();
    // Check each leaf's substitute name before asking Windows to follow
    // it. An absent original may be created, a dangling link may not.
    loop {
        match std::fs::symlink_metadata(&*path) {
            Ok(m) if !m.is_symlink() => break,
            Ok(_) => {}
            Err(e) if links.is_empty() && is_missing(&e) => break,
            Err(e) => return Err(e.into()),
        }
        if links.len() == 63 || links.iter().any(|link: &Link| link.name == *path) {
            return Err(invalid().into());
        }
        let link = read(path)?;
        // link_target already checked the relative flag and rejected
        // absolute names outside the NT prefix and rooted relative names.
        let next = match link.target.strip_prefix(r"\??\") {
            Some(name) => PathBuf::from(format!(r"\\?\{name}")),
            None => path.with_file_name(&link.target),
        };
        *path = disk_path(&next)?;
        links.push(link);
    }
    if let Some(first) = links.first() {
        *path = disk_path(&std::fs::canonicalize(&first.name)?)?;
    }
    Ok(links)
}

pub(super) fn verify(links: &[Link], path: &Path) -> Result<(), SaveError> {
    let Some(first) = links.first() else {
        return Ok(());
    };
    for link in links {
        if read(&link.name)? != *link {
            return Err(SaveError::Changed);
        }
    }
    if disk_path(&std::fs::canonicalize(&first.name)?)?.as_os_str() != path.as_os_str() {
        return Err(SaveError::Changed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::tests::Area;
    use std::fs;
    use std::os::windows::fs::{symlink_dir, symlink_file};

    #[test]
    fn both_links_are_rechecked_after_an_absolute_then_relative_parent_target() {
        let area = Area::new();
        let child = area.0.join("child");
        let target = area.0.join("docs").join("item");
        fs::create_dir(&child).unwrap();
        fs::create_dir(target.parent().unwrap()).unwrap();
        fs::write(&target, b"data").unwrap();
        let inner = child.join("inner");
        let mut path = area.0.join("outer");
        symlink_file(r"..\docs\item", &inner).unwrap();
        symlink_file(&inner, &path).unwrap();
        let links = resolve(&mut path).ok().unwrap();
        assert_eq!(links.len(), 2);
        assert_eq!(path, fs::canonicalize(&target).unwrap());
        assert!(verify(&links, &path).is_ok());
        fs::remove_file(&inner).unwrap();
        assert!(matches!(verify(&links, &path), Err(SaveError::Changed)));
        assert_eq!(fs::read(target).unwrap(), b"data");
    }

    #[test]
    fn a_directory_link_is_never_a_save_destination() {
        let area = Area::new();
        let child = area.0.join("child");
        let mut alias = area.0.join("alias");
        fs::create_dir(&child).unwrap();
        symlink_dir(&child, &alias).unwrap();
        assert!(matches!(resolve(&mut alias), Err(SaveError::Changed)));
        assert!(fs::symlink_metadata(alias).unwrap().is_symlink());
        assert_eq!(fs::read_dir(child).unwrap().count(), 0);
    }

    #[test]
    fn a_missing_name_is_creatable_but_a_dangling_or_cyclic_link_is_not() {
        let area = Area::new();
        let mut missing = area.0.join("missing");
        assert!(resolve(&mut missing).ok().unwrap().is_empty());
        let mut alias = area.0.join("alias");
        symlink_file("missing", &alias).unwrap();
        assert!(matches!(resolve(&mut alias), Err(SaveError::Io(e)) if is_missing(&e)));
        assert!(!missing.exists());
        symlink_file("ALIAS", &missing).unwrap();
        assert!(matches!(resolve(&mut missing), Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput));
        assert_eq!(fs::read_dir(&area.0).unwrap().count(), 2);
    }
}
