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
    walk(path, None)
}

fn walk(path: &mut PathBuf, expected: Option<&[Link]>) -> Result<Vec<Link>, SaveError> {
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
        if expected.is_some_and(|chain| chain.get(links.len()) != Some(&link)) {
            return Err(SaveError::Changed);
        }
        // link_target already checked the relative flag and rejected
        // absolute names outside the NT prefix and rooted relative names.
        let next = match link.target.strip_prefix(r"\??\") {
            Some(name) => PathBuf::from(format!(r"\\?\{name}")),
            // A ".." can step out of a junction via the name used to
            // open it. Do not replace this parent with its physical path.
            None => path.parent().ok_or_else(invalid)?.join(&link.target),
        };
        *path = disk_path(&next)?;
        links.push(link);
    }
    if expected.is_some_and(|chain| chain.len() != links.len()) {
        return Err(SaveError::Changed);
    }
    if let Some(first) = links.first() {
        // Never substitute an unexamined destination if Windows and
        // the step-by-step walk disagree about the chain.
        let opened = disk_path(&std::fs::canonicalize(&first.name)?)?;
        let walked = disk_path(&std::fs::canonicalize(&*path)?)?;
        if opened.as_os_str() != walked.as_os_str() {
            return Err(SaveError::Changed);
        }
        *path = opened;
    }
    Ok(links)
}

pub(super) fn verify(links: &[Link], path: &Path) -> Result<(), SaveError> {
    let Some(first) = links.first() else {
        return Ok(());
    };
    let mut current = first.name.clone();
    match walk(&mut current, Some(links)) {
        Err(SaveError::Io(e)) if is_missing(&e) => Err(SaveError::Changed),
        Err(e) => Err(e),
        Ok(_) if current.as_os_str() != path.as_os_str() => Err(SaveError::Changed),
        Ok(_) => Ok(()),
    }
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
    fn a_relative_file_link_uses_the_directory_behind_the_junction() {
        let area = Area::new();
        let left = area.0.join("left");
        let right = area.0.join("right");
        let real = right.join("real");
        fs::create_dir(&left).unwrap();
        fs::create_dir_all(real.join("child")).unwrap();
        let junction = left.join("via");
        crate::files::tests::junction(&junction, &real);
        // This '..' stays inside the junction. Leaving the junction via
        // '..' is tested separately with both real and aliased opens.
        let leaf = junction.join(r"child\entry");
        let next = real.join("next");
        let data = real.join("data");
        let decoy = left.join("next");
        fs::write(&data, b"real").unwrap();
        symlink_file(r"..\next", real.join(r"child\entry")).unwrap();
        symlink_file("data", &next).unwrap();
        for has_decoy in [false, true] {
            if has_decoy {
                fs::write(&decoy, b"unrelated").unwrap();
            }
            assert_eq!(fs::read(&leaf).unwrap(), b"real");
            let mut path = leaf.clone();
            let links = match resolve(&mut path) {
                Ok(links) => links,
                Err(SaveError::Io(e)) => panic!("resolve {path:?}: {e}"),
                Err(_) => panic!("unexpected change at {path:?}"),
            };
            assert_eq!(links.len(), 2);
            assert_eq!(path, fs::canonicalize(&data).unwrap());
            assert!(verify(&links, &path).is_ok());
            // Same destination, different intervening link.
            let former = right.join(if has_decoy { "second" } else { "first" });
            fs::rename(&next, former).unwrap();
            symlink_file("data", &next).unwrap();
            assert!(matches!(verify(&links, &path), Err(SaveError::Changed)));
        }
        assert_eq!(fs::read(&data).unwrap(), b"real");
        assert_eq!(fs::read(&decoy).unwrap(), b"unrelated");
        fs::remove_dir(junction).unwrap();
    }

    #[test]
    fn a_link_whose_file_disappears_during_save_reports_a_change() {
        let area = Area::new();
        let data = area.0.join("data");
        let mut path = area.0.join("alias");
        fs::write(&data, b"original").unwrap();
        symlink_file("data", &path).unwrap();
        let links = resolve(&mut path).ok().unwrap();
        let moved = area.0.join("moved");
        fs::rename(data, &moved).unwrap();
        assert!(matches!(verify(&links, &path), Err(SaveError::Changed)));
        assert_eq!(fs::read(moved).unwrap(), b"original");
    }

    #[test]
    fn a_replaced_or_missing_first_link_invalidates_the_chain() {
        let area = Area::new();
        let data = area.0.join("data");
        let first = area.0.join("entry");
        fs::write(&data, b"original").unwrap();
        symlink_file("data", &first).unwrap();
        let mut path = first.clone();
        let links = resolve(&mut path).ok().unwrap();
        assert_eq!(links.len(), 1);
        fs::remove_file(&first).unwrap();
        assert!(matches!(verify(&links, &path), Err(SaveError::Changed)));
        fs::write(&first, b"replacement").unwrap();
        assert!(matches!(verify(&links, &path), Err(SaveError::Changed)));
        assert_eq!(fs::read(first).unwrap(), b"replacement");
        assert_eq!(fs::read(data).unwrap(), b"original");
    }

    #[test]
    fn an_acyclic_chain_over_the_limit_is_refused_before_following_it() {
        let area = Area::new();
        let data = area.0.join("64");
        fs::write(&data, b"unchanged").unwrap();
        for index in 0..64 {
            symlink_file((index + 1).to_string(), area.0.join(index.to_string())).unwrap();
        }
        let mut first = area.0.join("0");
        assert!(matches!(resolve(&mut first), Err(SaveError::Io(e)) if e.kind() == io::ErrorKind::InvalidInput));
        assert_eq!(first, area.0.join("63"));
        assert_eq!(fs::read(data).unwrap(), b"unchanged");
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
