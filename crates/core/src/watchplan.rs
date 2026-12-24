//! How files are grouped and how often they are looked at for changes made by others.
use std::time::Duration;

/// The tab on screen.
pub const FRONT: Duration = Duration::from_secs(1);
/// Tabs behind it; each is looked at again as soon as it is shown.
pub const BACK: Duration = Duration::from_secs(5);
/// The longest wait for a server that does not answer.
pub const LONGEST: Duration = Duration::from_secs(30);

/// The drive or share of a full path, which fail as a whole. Looked up in the text only:
/// asking the system could itself hang.
pub fn group(path: &str) -> String {
    let p = path.replace('/', "\\").to_lowercase();
    let p = match p.strip_prefix(r"\\?\") {
        Some(rest) => match rest.strip_prefix(r"unc\") {
            Some(share) => format!(r"\\{share}"),
            None => rest.to_string(),
        },
        None => p,
    };
    if let Some(unc) = p.strip_prefix(r"\\") {
        let mut parts = unc.split('\\');
        let server = parts.next().unwrap_or_default();
        return match parts.next() {
            Some(share) => format!(r"\\{server}\{share}"),
            None => format!(r"\\{server}"),
        };
    }
    p.split('\\').next().unwrap_or_default().to_string()
}

/// The wait after another failed attempt to reach a group.
pub fn longer(wait: Duration) -> Duration {
    (wait.max(FRONT) * 2).min(LONGEST)
}

/// Windows error numbers that mean the drive or server is away, not that the file is.
pub fn unreachable(code: i32) -> bool {
    // Not ready, network path or name gone or bad, time-out, network down or unreachable.
    matches!(code, 21 | 51 | 53 | 54 | 59 | 64 | 67 | 121 | 1203 | 1222 | 1231 | 1232 | 1256)
}
