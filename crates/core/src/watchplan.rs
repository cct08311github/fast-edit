//! How files are grouped and how often they are looked at for changes made by others.
use std::time::Duration;

/// The tab on screen.
pub const FRONT: Duration = Duration::from_secs(1);
/// Tabs behind it; each is looked at again as soon as it is shown.
pub const BACK: Duration = Duration::from_secs(5);
/// The least time between two looks at tabs behind, in one group: with the one on screen,
/// about ten looks a second at most.
pub const GAP: Duration = Duration::from_millis(112);

/// How often each of `n` tabs behind is looked at, stretched so that together they stay
/// within that pace.
pub fn behind(n: usize) -> Duration {
    BACK.max(GAP * n.min(u32::MAX as usize) as u32)
}
/// Whether what was found differs from what was last told, which it then becomes.
pub fn news(told: &mut Option<&'static str>, found: Option<&'static str>) -> bool {
    std::mem::replace(told, found) != found
}
/// The longest wait for a server that does not answer.
pub const LONGEST: Duration = Duration::from_secs(30);

/// The drive or share of a full path, which fail as a whole. Looked up in the text only:
/// asking the system could itself hang.
pub fn group(path: &str) -> String {
    let p = path.replace('/', "\\").to_lowercase();
    let p = match p.strip_prefix(r"\\?\").or_else(|| p.strip_prefix(r"\\.\")) {
        Some(rest) => match rest.strip_prefix(r"unc\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        None => p,
    };
    if let Some(unc) = p.strip_prefix(r"\\") {
        let mut parts = unc.split('\\').filter(|s| !s.is_empty());
        let server = parts.next().unwrap_or_default();
        return match parts.next() {
            Some(share) => format!(r"\\{server}\{share}"),
            None => format!(r"\\{server}"),
        };
    }
    p.split('\\').next().unwrap_or_default().to_string()
}

/// Whether a group is a network share by its name.
pub fn is_share(group: &str) -> bool {
    group.starts_with(r"\\")
}

/// The wait after another failed attempt to reach a group.
pub fn longer(wait: Duration) -> Duration {
    wait.max(FRONT).saturating_mul(2).min(LONGEST)
}

/// Windows error numbers that mean the drive or server is away, not that the file is.
pub fn unreachable(code: i32) -> bool {
    // Invalid drive or not ready; network errors. A missing parent (3)
    // alone says nothing about the drive: the watcher must check its root.
    matches!(code, 15 | 21 | 51 | 53 | 54 | 55 | 59 | 64 | 67 | 121 | 1167 | 1203 | 1222 | 1225 | 1231 | 1232 | 1236 | 1256)
}
