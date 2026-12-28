//! A normal save may go through an existing file symlink. Remember the
//! names the person used as well as the file that will actually be replaced.
use super::*;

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
        Err(e)
            if e.kind() == io::ErrorKind::NotFound
                && !e.raw_os_error().is_some_and(watchplan::unreachable) =>
        {
            return Err(SaveError::Changed);
        }
        result => result?,
    };
    if !disk_handle(&file) || !file.metadata()?.is_symlink() {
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
            Err(e) if e.kind() == io::ErrorKind::NotFound && links.is_empty() => break,
            Err(e) => return Err(e.into()),
        }
        if links.len() == 63 || links.iter().any(|link: &Link| link.name == *path) {
            return Err(invalid().into());
        }
        let link = read(path)?;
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
