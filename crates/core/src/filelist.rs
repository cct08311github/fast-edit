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
