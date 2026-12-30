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

/// Whether two full paths compete for one spelling in the tab list.
/// A match is not proof of identity: a directory can be case-sensitive.
pub fn same_path(a: &str, b: &str) -> bool {
    path_key(a) == path_key(b)
}

/// Fold only reversible, single-character case pairs. Unicode lowercasing
/// alone would merge the Kelvin sign with K or expand İ into two characters.
/// Neither spelling should silently redirect a recent file or a stored draft.
fn fold_letter(c: char) -> char {
    if c.is_ascii() {
        return c.to_ascii_lowercase();
    }
    let mut lower = c.to_lowercase();
    let Some(one) = lower.next() else { return c };
    if one == c || lower.next().is_some() {
        return c;
    }
    let mut upper = one.to_uppercase();
    if upper.next() == Some(c) && upper.next().is_none() { one } else { c }
}

/// The same spelling test for sets of tabs and recent files. Use file
/// identity separately, including before replacing any existing file.
pub fn path_key(p: &str) -> String {
    let p: String = p.chars().map(|c| if c == '/' { '\\' } else { fold_letter(c) }).collect();
    match p.strip_prefix(r"\\?\unc\") {
        Some(share) => format!(r"\\{share}"),
        None => p.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(p),
    }
}

/// Whether two open files are one, from what their identities say (`None` if there are
/// none) and where each really is, as NT device paths such as
/// `\Device\HarddiskVolume2\a\b` or `\Device\Mup\server\share\b`. A copied disk may
/// repeat both the volume serial and the file identity, so matching identities count
/// only on one volume, or on one share of one server. A share may be another road to a
/// local disk, and a server known by another name may be a copy of this one with every
/// identity, share and path the same; then neither answer is given. The one exception
/// is a server named once in short and once in full. This assumes the short
/// name refers to that host. Cloned volumes on different domains can be
/// indistinguishable here. Do not chain this comparison across hosts or
/// use it as permission to replace a file.
pub fn one_file(by_id: Option<bool>, a: &str, b: &str) -> Option<bool> {
    // A path may have been replaced between the two opens.
    if by_id == Some(false) {
        return Some(false);
    }
    let (a, b) = (Place::of(a)?, Place::of(b)?);
    // A directory can be case-sensitive. Without an ID, different
    // spellings of the tail do not prove these are the same file.
    if a == b {
        return Some(true);
    }
    if by_id != Some(true) {
        return by_id;
    }
    match (a.remote, b.remote) {
        (false, false) => Some(a.host == b.host),
        (true, true) if a.share != b.share => None,
        (true, true) if a.host == b.host => Some(true),
        (true, true) if short_and_full(&a.host, &b.host) && a.rest.to_lowercase() == b.rest.to_lowercase() => Some(true),
        _ => None,
    }
}

/// An NT device path taken apart.
#[derive(PartialEq)]
struct Place<'a> {
    remote: bool,
    /// The server, or the device of a local volume; both in lower case, as is the share.
    host: String,
    share: String,
    rest: &'a str,
}

impl<'a> Place<'a> {
    fn of(path: &'a str) -> Option<Place<'a>> {
        const PREFIX: &str = r"\Device\";
        if !path.get(..PREFIX.len())?.eq_ignore_ascii_case(PREFIX) {
            return None;
        }
        let mut rest = &path[PREFIX.len()..];
        if rest.contains(['/', '\0']) || rest.split('\\').any(|part| part.trim().is_empty() || matches!(part, "." | "..")) {
            return None;
        }
        let mut next = || {
            let (part, left) = rest.split_once('\\').unwrap_or((rest, ""));
            rest = left;
            part.to_lowercase()
        };
        let device = next();
        let remote = device == "mup" || device.ends_with("redirector");
        if !remote {
            return (!rest.is_empty()).then_some(Place { remote, host: device, share: String::new(), rest });
        }
        // A mapped drive may be spelled with the redirector and the drive's logon
        // session ahead of the server, each starting with a semicolon.
        let mut host = next();
        if device == "mup" && host == "lanmanredirector" {
            host = next();
        }
        while host.starts_with(';') {
            host = next();
        }
        let share = next();
        (!rest.is_empty()).then_some(Place { remote, host, share, rest })
    }
}

/// Whether one name is the other's first label: `files` and `files.example.test`. An
/// address is not a name.
fn short_and_full(a: &str, b: &str) -> bool {
    let (short, full) = if a.contains('.') { (b, a) } else { (a, b) };
    !short.contains('.')
        && !short.bytes().all(|c| c.is_ascii_digit())
        && full.parse::<std::net::IpAddr>().is_err()
        && !full.ends_with(".ipv6-literal.net")
        && full.split_once('.').is_some_and(|(first, _)| first == short)
}
