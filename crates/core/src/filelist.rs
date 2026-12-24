//! What the file dialog returns when several files may be chosen.

/// NUL-separated text ended by an empty entry: either one full path, or a folder
/// followed by the names in it. Returns (folder, name) pairs; a lone path has no name.
pub fn chosen(buf: &[u16]) -> Vec<(&[u16], Option<&[u16]>)> {
    let parts: Vec<&[u16]> = buf.split(|&c| c == 0).take_while(|p| !p.is_empty()).collect();
    match parts.split_first() {
        Some((only, [])) => vec![(*only, None)],
        Some((folder, names)) => names.iter().map(|n| (*folder, Some(*n))).collect(),
        None => vec![],
    }
}

/// Whether two full Windows paths are spelled for the same place. Only the text is
/// compared; another route to the same file is found by its identity instead.
pub fn same_path(a: &str, b: &str) -> bool {
    let plain = |p: &str| {
        let p = p.replace('/', "\\").to_lowercase();
        match p.strip_prefix(r"\\?\unc\") {
            Some(share) => format!(r"\\{share}"),
            None => p.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(p),
        }
    };
    plain(a) == plain(b)
}

/// Whether two open files are one, from what their identities say (`None` if there are
/// none) and where each really is, as NT device paths such as
/// `\Device\HarddiskVolume2\a\b` or `\Device\Mup\server\share\b`. A copied disk may
/// repeat both the volume serial and the file identity, so matching identities count
/// only on one volume. A share may be another road to a local disk or to the very same
/// server, which the paths cannot tell; then neither answer is given.
pub fn one_file(by_id: Option<bool>, a: &str, b: &str) -> Option<bool> {
    if a == b {
        return Some(true);
    }
    if by_id != Some(true) {
        return by_id;
    }
    // The volume, and whether it is reached over the network.
    let volume = |p: &str| {
        let mut parts = p.split('\\').skip(2);
        let device = parts.next().unwrap_or_default().to_lowercase();
        let remote = device == "mup" || device.ends_with("redirector");
        let share: Vec<&str> = if remote { parts.take(2).collect() } else { vec![] };
        (remote, format!("{device}\\{}", share.join("\\").to_lowercase()))
    };
    match (volume(a), volume(b)) {
        (x, y) if x == y => Some(true),
        ((false, _), (false, _)) => Some(false),
        _ => None,
    }
}
