//! Identify network roots before asking permission. Never open the path,
//! query a network provider or follow a link as part of this check.

#[derive(Clone)]
enum Root {
    Drive(u8, String),
    Local,
    Server { host: String, unc: Option<String> },
    Unknown,
}

/// Only keep a snapshot for one request. Even a failed lookup is cached.
#[derive(Default)]
pub(super) struct Drives([Option<Binding>; 26]);

struct Binding {
    root: Root,
    target: Option<std::sync::Arc<str>>,
}

impl Binding {
    fn new(letter: u8, target: Option<String>) -> Self {
        let root = target.as_deref().map_or(Root::Unknown, |name| device(name, Some(letter)));
        Self { root, target: target.map(Into::into) }
    }
}

pub(super) type Mapping = Vec<std::sync::Arc<str>>;

// Bound each allocation while joining drive mappings. A UTF-16 unit
// takes at most three UTF-8 bytes. Check the exact protocol limit on
// the full name, including the drive or share, before using it.
fn prepend(tail: &mut String, sub: &str) -> Option<()> {
    if sub.len() + tail.len() > 3 * 32_000 {
        return None;
    }
    tail.insert_str(0, sub);
    Some(())
}

impl Drives {
    /// None means a local volume. An empty server name means that the
    /// location is unknown and cannot be used unattended.
    pub(super) fn remote(&mut self, path: &str) -> Option<String> {
        self.resolve(path, query)
    }

    /// Preserve each exact device spelling for the duration of the prompt.
    /// Comparing only the broad drive class misses local-to-local changes.
    pub(super) fn mapping(&mut self, path: &str) -> Option<Mapping> {
        self.remote(path);
        let Root::Drive(mut letter, _) = drive(path) else { return None };
        let mut chain = Vec::new();
        for _ in 0..self.0.len() {
            let binding = self.0[usize::from(letter - b'A')].as_ref()?;
            chain.push(binding.target.clone()?);
            let Root::Drive(next, _) = binding.root else { return Some(chain) };
            letter = next;
        }
        None
    }

    /// Resolve the exact UNC spelling for an SMB drive without opening
    /// anything. Only this spelling can outlive a change to the mapping.
    /// Keep share and directory case, including any nested SUBST paths.
    pub(super) fn mapped(&mut self, path: &str) -> Option<String> {
        if !fast_protocol::is_path_accepted(path) || self.remote(path)?.is_empty() {
            return None;
        }
        let Root::Drive(mut letter, mut tail) = drive(path) else { return None };
        for _ in 0..self.0.len() {
            match &self.0[usize::from(letter - b'A')].as_ref()?.root {
                Root::Drive(next, sub) => {
                    prepend(&mut tail, sub)?;
                    letter = *next;
                }
                Root::Server { unc: Some(root), .. } => {
                    let name = format!(r"\\{root}{tail}");
                    return fast_protocol::is_path_accepted(&name).then_some(name);
                }
                _ => return None,
            }
        }
        None
    }

    /// A local path with SUBST replaced by the folder it names, as `X:\…`.
    pub(super) fn actual(&mut self, path: &str) -> Option<String> {
        // Internal paths may have an extended drive prefix. Don't fix
        // slashes or trim an invalid name while expanding a mapping.
        let plain = path.strip_prefix(r"\\?\").unwrap_or(path);
        if !fast_protocol::is_path_accepted(plain) || self.remote(path).is_some() {
            return None;
        }
        let Root::Drive(mut letter, mut tail) = drive(plain) else { return None };
        for step in 0..self.0.len() {
            match &self.0[usize::from(letter - b'A')].as_ref()?.root {
                Root::Drive(next, sub) => {
                    prepend(&mut tail, sub)?;
                    letter = *next;
                }
                Root::Local if step == 0 && !path.starts_with('\\') => return Some(path.to_owned()),
                // drive() strips the separator used to join SUBST targets.
                // A bare drive letter would mean its current directory.
                Root::Local => {
                    if tail.is_empty() {
                        tail.push('\\');
                    }
                    let name = format!("{}:{tail}", char::from(letter));
                    return fast_protocol::is_path_accepted(&name).then_some(name);
                }
                _ => return None,
            }
        }
        None
    }

    /// For an unattended move, pin the direct local device instead of
    /// resolving a possibly reassigned drive letter for each component.
    #[cfg(any(windows, test))]
    pub(super) fn local_device(&mut self, path: &str) -> Option<String> {
        // Callers address the first component at byte 3. Never strip
        // an extended path prefix here or resolve a SUBST on their behalf.
        let Root::Drive(letter, _) = drive(path) else { return None };
        let binding = self.binding(letter, query);
        binding.target.as_deref().filter(|s| direct_device(s)).map(str::to_owned)
    }

    fn binding(&mut self, letter: u8, lookup: impl FnOnce(u8) -> Option<String>) -> &Binding {
        self.0[usize::from(letter - b'A')].get_or_insert_with(|| Binding::new(letter, lookup(letter)))
    }

    fn letter_for(&mut self, device: &str, mut lookup: impl FnMut(u8) -> Option<String>) -> Option<u8> {
        (b'A'..=b'Z').find(|&letter| self.binding(letter, &mut lookup).target.as_deref() == Some(device))
    }

    #[cfg(test)]
    pub(super) fn simulated(letter: u8, target: &str) -> Self {
        let mut drives = Self::default();
        drives.set(letter, target);
        drives
    }

    #[cfg(test)]
    pub(super) fn set(&mut self, letter: u8, target: &str) {
        self.0[usize::from(letter - b'A')] = Some(Binding::new(letter, Some(target.to_owned())));
    }

    fn resolve(&mut self, path: &str, mut lookup: impl FnMut(u8) -> Option<String>) -> Option<String> {
        let mut root = path_root(&path.replace('/', r"\"));
        // A SUBST can itself point at a mapped drive or another SUBST.
        // After 26 letters we must have a cycle. Never recurse.
        for _ in 0..self.0.len() {
            let Root::Drive(letter, _) = root else { break };
            root = self.binding(letter, &mut lookup).root.clone();
        }
        match root {
            Root::Local => None,
            Root::Server { host, .. } => Some(host),
            Root::Drive(..) | Root::Unknown => Some(String::new()),
        }
    }
}

#[cfg(windows)]
fn query(letter: u8) -> Option<String> {
    target_of(&format!("{}:", char::from(letter)))
}

/// A drive letter that names the same device as this volume.
#[cfg(windows)]
pub(super) fn volume_letter(volume: &str, drives: &mut Drives) -> Option<u8> {
    drives.letter_for(&target_of(volume)?, query)
}

#[cfg(windows)]
fn target_of(name: &str) -> Option<String> {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::QueryDosDeviceW;

    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut buffer = vec![0u16; 32_768];
    // SAFETY: name is a live, terminated device name and the binding
    // passes the size of this writable slice in UTF-16 code units.
    let n = unsafe { QueryDosDeviceW(PCWSTR(name.as_ptr()), Some(&mut buffer)) } as usize;
    current(buffer.get(..n)?)
}

// Only the first mapping is current. Never fall back to a stale mapping,
// even if the first entry is unreadable.
fn current(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|&u| u == 0)?;
    if end == 0 {
        return None;
    }
    String::from_utf16(&buffer[..end]).ok()
}

#[cfg(not(windows))]
fn query(_: u8) -> Option<String> {
    None
}

/// A literal UNC name only. No drive or network lookup on the window thread.
#[cfg(windows)]
pub(super) fn unc_host(path: &str) -> Option<String> {
    match path_root(path) {
        Root::Server { host, .. } => Some(host),
        _ => None,
    }
}

fn path_root(path: &str) -> Root {
    if let Some(rest) = path.strip_prefix(r"\\?\") {
        return dos_root(rest);
    }
    if let Some(unc) = path.strip_prefix(r"\\") {
        return server(unc);
    }
    drive(path)
}

fn dos_root(path: &str) -> Root {
    if path.get(..4).is_some_and(|s| s.eq_ignore_ascii_case(r"UNC\")) {
        return server(&path[4..]);
    }
    drive(path)
}

// A mapping may end with one separator. Preserve repeated separators
// so the protocol check can reject an empty component, even at a root.
fn without_separator(path: &str) -> &str {
    path.strip_suffix('\\').filter(|p| !p.ends_with('\\')).unwrap_or(path)
}

fn drive(path: &str) -> Root {
    match path.as_bytes() {
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic() => {
            Root::Drive(letter.to_ascii_uppercase(), without_separator(&path[2..]).to_owned())
        }
        _ => Root::Unknown,
    }
}

fn server(unc: &str) -> Root {
    let mut parts = unc.split('\\');
    let (Some(host), Some(share)) = (parts.next(), parts.next()) else { return Root::Unknown };
    // Validate the root even for local mappings that didn't come through
    // the protocol. Never treat a device namespace as a server.
    if !fast_protocol::is_path_accepted(&format!(r"\\{host}\{share}")) {
        return Root::Unknown;
    }
    // Avoid merging distinct names through Unicode case folding.
    Root::Server { host: host.to_ascii_lowercase(), unc: Some(without_separator(unc).to_owned()) }
}

fn direct_device(name: &str) -> bool {
    matches!(device(name, None), Root::Local) && name.matches('\\').count() == 2
}

/// Only for NT names obtained from an open file, never a drive mapping.
#[cfg(any(windows, test))]
pub(crate) fn local_disk_name(path: &std::path::Path) -> bool {
    // A file name can contain unpaired UTF-16 units. Only the device
    // prefix is ASCII. Compare the actual full names separately as OsStr.
    let raw = path.as_os_str().as_encoded_bytes();
    let Some(end) = (0..raw.len()).filter(|&i| raw[i] == b'\\').nth(2) else { return false };
    std::str::from_utf8(&raw[..end]).is_ok_and(direct_device)
}

fn device(target: &str, letter: Option<u8>) -> Root {
    let lower = target.to_ascii_lowercase();
    if let Some(path) = target.strip_prefix(r"\??\") {
        return dos_root(path);
    }
    let Some(rest) = lower.strip_prefix(r"\device\") else { return Root::Unknown };
    let (name, mut path) = rest.split_once('\\').unwrap_or((rest, ""));
    // A mapping below a numbered disk can conceal a reparse point in
    // the omitted path. Only the exact device names a direct volume.
    if rest == name
        && ["harddiskvolume", "cdrom", "floppy"]
            .iter()
            .any(|prefix| name.strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
    {
        return Root::Local;
    }
    // Accept at most one SMB provider followed by at most one drive
    // and logon identifier. Other providers can name a host but cannot
    // supply a UNC spelling that may be used after a drive is remapped.
    let mut smb = match name {
        "mup" if path.starts_with(r"webdavredirector\") || path.starts_with(r"rdpdr\") => {
            let Some((_, tail)) = path.split_once('\\') else { return Root::Unknown };
            path = tail;
            false
        }
        "mup" => {
            path = path.strip_prefix(r"lanmanredirector\")
                .or_else(|| path.strip_prefix(r";lanmanredirector\"))
                .unwrap_or(path);
            true
        }
        "lanmanredirector" => true,
        "webdavredirector" | "rdpdr" => false,
        _ => return Root::Unknown,
    };
    if path.starts_with(';') {
        let (identifier, rest) = path.split_once('\\').unwrap_or((path, ""));
        smb &= matches!(identifier.as_bytes(), [b';', drive, b':', id @ ..]
            if Some(drive.to_ascii_uppercase()) == letter && (1..=16).contains(&id.len())
                && id.iter().all(u8::is_ascii_hexdigit));
        path = rest;
    }
    while path.starts_with(';') {
        smb = false;
        let Some((_, rest)) = path.split_once('\\') else { return Root::Unknown };
        path = rest;
    }
    let mut root = server(&target[target.len() - path.len()..]);
    if !smb {
        if let Root::Server { unc, .. } = &mut root {
            *unc = None;
        }
    }
    root
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_valid_current_mapping_is_used() {
        let remote = r"\Device\Mup\host\share";
        let old = r"\Device\HarddiskVolume2";
        let entries: Vec<_> = format!("{remote}\0{old}\0\0").encode_utf16().collect();
        assert_eq!(current(&entries).as_deref(), Some(remote));
        for mut bad in [vec![0], vec![0xd800, 0]] {
            bad.extend(old.encode_utf16().chain([0, 0]));
            assert_eq!(current(&bad), None);
        }
        assert_eq!(current(&[]), None);
        assert_eq!(current(&old.encode_utf16().collect::<Vec<_>>()), None);
    }

    #[test]
    fn a_mapping_keeps_exact_substitutions_devices_and_lookup_failures_distinct() {
        let path = r"X:\file";
        let mut original = Drives::simulated(b'X', r"\??\Y:\Old");
        original.set(b'Y', r"\Device\HarddiskVolume1");
        let mapped = original.mapping(path).unwrap();
        assert_eq!(mapped.len(), 2);
        assert_eq!(mapped, original.mapping(path).unwrap());
        original.set(b'Y', r"\Device\HarddiskVolume2");
        assert_ne!(mapped, original.mapping(path).unwrap());
        original.set(b'Y', r"\Device\HarddiskVolume1");
        original.set(b'X', r"\??\Y:\old");
        assert_ne!(mapped, original.mapping(path).unwrap());
        original.set(b'Y', r"\??\X:\loop");
        assert!(original.mapping(path).is_none());

        let mut unknown = Drives::simulated(b'X', r"\Device\UnknownA");
        let seen = unknown.mapping(path).unwrap();
        unknown.set(b'X', r"\Device\UnknownB");
        assert_ne!(seen, unknown.mapping(path).unwrap());
        let mut failed = Drives::default();
        assert_eq!(failed.resolve(path, |_| None), Some(String::new()));
        assert!(failed.mapping(path).is_none());
    }

    #[test]
    fn unc_names_use_only_the_server_without_a_lookup() {
        let mut drives = Drives::default();
        for path in [r"\\HoSt\share", r"\\?\uNc\HOST\other\file", "//host/share/file"] {
            assert_eq!(drives.resolve(path, |_| unreachable!()).as_deref(), Some("host"));
        }
        assert_eq!(drives.remote(r"\\host.example.test\share").as_deref(), Some("host.example.test"));
        for path in [r"\\.\C:\file", r"\\?\GLOBALROOT\Device\folder", r"\\host", r"\\\share", r"\\host@SSL\share", r"C:file", ""] {
            assert_eq!(drives.resolve(path, |_| unreachable!()).as_deref(), Some(""));
        }
    }

    #[test]
    fn a_resolved_disk_name_cannot_be_a_share_or_a_drive_letter() {
        use std::path::Path;
        assert!(local_disk_name(Path::new(r"\Device\HarddiskVolume8\a.tmp")));
        for name in [r"X:\a.tmp", r"\Device\Mup\host\share\a.tmp", r"\Device\HarddiskVolume8x\a.tmp"] {
            assert!(!local_disk_name(Path::new(name)));
        }
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStringExt;
            let odd = std::ffi::OsString::from_wide(&[0xd800]);
            assert!(local_disk_name(&Path::new(r"\Device\HarddiskVolume8").join(&odd).join("a.tmp")));
            assert!(!local_disk_name(&Path::new(r"\Device\Mup").join(&odd).join("a.tmp")));
        }
    }

    #[test]
    fn a_direct_device_uses_the_requests_snapshot_and_only_plain_drive_paths() {
        let disk = r"\Device\HarddiskVolume31415";
        let mut drives = Drives::simulated(b'X', disk);
        drives.set(b'S', r"\??\X:\folder");
        drives.set(b'N', r"\Device\Mup\host\share");
        assert_eq!(drives.remote(r"x:\file"), None);
        assert_eq!(drives.local_device(r"X:\other").as_deref(), Some(disk));
        for name in [r"\\?\X:\file", r"\\?\UNC\host\share", r"X:file", r"X:/file", r"S:\file", r"N:\file"] {
            assert_eq!(drives.local_device(name), None, "{name}");
        }
        let mut failed = Drives::default();
        assert_eq!(failed.resolve(r"X:\file", |_| None).as_deref(), Some(""));
        assert_eq!(failed.local_device(r"X:\other"), None);
    }

    #[test]
    fn a_volume_lookup_does_not_refresh_already_examined_drive_letters() {
        let disk = r"\Device\HarddiskVolume31415";
        let mut drives = Drives::simulated(b'A', r"\Device\HarddiskVolume2");
        assert_eq!(drives.resolve(r"B:\file", |_| None).as_deref(), Some(""));
        assert_eq!(drives.letter_for(disk, |letter| {
            assert_eq!(letter, b'C');
            Some(disk.to_owned())
        }), Some(b'C'));
        assert_eq!(drives.letter_for(disk, |_| panic!("repeated drive query")), Some(b'C'));
        assert_eq!(drives.local_device(r"C:\file").as_deref(), Some(disk));
    }

    #[test]
    fn unattended_checks_require_the_exact_local_device() {
        assert!(direct_device(r"\Device\HarddiskVolume22"));
        for name in [r"\Device\HarddiskVolume22\other", r"\Device\Mup\server\share", r"\??\D:\", r"\Device\Unknown"] {
            assert!(!direct_device(name));
        }
    }

    #[test]
    fn a_drive_mapped_below_a_device_is_not_a_direct_disk() {
        for disk in [r"\Device\HarddiskVolume22", r"\DEVICE\CdRom0", r"\Device\Floppy1"] {
            let mut drives = Drives::simulated(b'X', disk);
            assert_eq!(drives.remote(r"X:\file"), None);
            assert_eq!(drives.actual(r"X:\file").as_deref(), Some(r"X:\file"));
            for suffix in [r"\", r"\folder", r"\folder\child"] {
                let mut drives = Drives::simulated(b'X', &format!("{disk}{suffix}"));
                drives.set(b'S', r"\??\X:\sub");
                for name in [r"X:\file", r"S:\file"] {
                    assert_eq!(drives.remote(name).as_deref(), Some(""), "{disk}{suffix}");
                    assert_eq!(drives.actual(name), None);
                }
            }
        }
    }

    #[test]
    fn mapped_paths_use_the_same_server_as_unc() {
        for target in [
            r"\Device\Mup\HOST\share",
            r"\Device\Mup\;LanmanRedirector\;Z:0000000000000001\Host\Share",
            r"\Device\Mup\;Z:0000000000000001\host\share",
            r"\Device\Mup\LanmanRedirector\Host\share",
            r"\Device\LanmanRedirector\;Z:0000000000000001\Host\share",
            r"\Device\WebDavRedirector\;Z:0000000000000001\Host\share",
            r"\??\UNC\Host\share\dir",
        ] {
            let mut drives = Drives::default();
            assert_eq!(drives.resolve(r"\\?\z:\file", |_| Some(target.into())).as_deref(), Some("host"), "{target}");
            assert_eq!(drives.resolve(r"Z:\other", |_| unreachable!()), drives.remote(r"\\HOST\share"));
        }
    }

    #[test]
    fn the_prompt_names_the_host_and_never_reuses_a_non_smb_mapping_as_unc() {
        for provider in ["WebDavRedirector", ";WebDavRedirector", "rdpdr", ";RDPDR"] {
            for tail in [r"Host\Share", r";Z:1\Host\Share"] {
                let mut drives = Drives::default();
                let target = format!(r"\Device\Mup\{provider}\{tail}");
                let path = r"Z:\file";
                assert_eq!(drives.resolve(path, |_| Some(target.clone())).as_deref(), Some("host"), "{target}");
                assert!(drives.mapped(path).is_none(), "{target}");
            }
        }
    }

    #[test]
    fn only_an_exact_smb_root_can_be_kept_after_a_drive_is_reassigned() {
        let mut drives = Drives::default();
        let name = r"Z:\Report\檔案.txt";
        for target in [
            r"\Device\Mup\Server\Team\Sub",
            r"\Device\Mup\;LanmanRedirector\;Z:12\Server\Team\Sub",
            r"\Device\Mup\LanmanRedirector\;z:0123456789AbCdEf\Server\Team\Sub",
            r"\Device\LanmanRedirector\;Z:12\Server\Team\Sub",
            r"\??\UNC\Server\Team\Sub",
        ] {
            let mut mapping = Drives::default();
            assert_eq!(mapping.resolve(name, |_| Some(target.into())).as_deref(), Some("server"));
            assert_eq!(mapping.mapped(name).as_deref(), Some(r"\\Server\Team\Sub\Report\檔案.txt"));
        }
        for target in [
            r"\Device\WebDavRedirector\;Z:1\Host\Share",
            r"\Device\Mup\;WebDavRedirector\;Z:1\Host\Share",
            r"\Device\Mup\WebDavRedirector\Host\Share",
            r"\Device\Mup\rdpdr\Host\Share",
            r"\Device\Mup\;unknown\Host\Share",
            r"\Device\Mup\;Z:\Host\Share",
            r"\Device\Mup\;Z:nothex\Host\Share",
            r"\Device\Mup\;Z:0123456789abcdef0\Host\Share",
            r"\Device\Mup\;Y:12\Host\Share",
            r"\Device\Mup\;Z:1\;Z:2\Host\Share",
            r"\Device\Mup\;Z:1\;LanmanRedirector\Host\Share",
            r"\Device\Mup\;LanmanRedirector\;LanmanRedirector\Host\Share",
            r"\Device\LanmanRedirector\;Z:nothex\Host\Share",
            r"\Device\rdpdr\Host\Share",
            r"\Device\Mup\Host\Share\..\outside",
            r"\Device\Mup\Host\Share\bad.",
            r"\Device\Mup\Host\pipe",
        ] {
            let mut mapping = Drives::default();
            mapping.resolve(name, |_| Some(target.into()));
            assert!(mapping.mapped(name).is_none(), "{target}");
        }
        drives.resolve(name, |_| Some(r"\Device\Mup\original\share".into()));
        let fixed = drives.mapped(name).unwrap();
        let mut later = Drives::default();
        later.resolve(name, |_| Some(r"\Device\Mup\replacement\share".into()));
        assert_ne!(later.mapped(name).as_ref(), Some(&fixed));
        assert_eq!(fixed, r"\\original\share\Report\檔案.txt");
        assert!(drives.mapped(r"Z:\file:stream").is_none());
    }

    #[test]
    fn subst_follows_the_mapping_once_per_letter_in_each_batch() {
        let mut drives = Drives::default();
        let mut calls = Vec::new();
        let mut lookup = |letter| {
            calls.push(letter);
            Some(
                match letter {
                    b'A' => r"\??\b:\folder",
                    b'B' => r"\??\Z:\sub",
                    b'Z' => r"\Device\Mup\HOST\share",
                    b'X' => r"\??\c:\folder",
                    b'C' => r"\Device\HarddiskVolume12",
                    _ => unreachable!(),
                }
                .to_owned(),
            )
        };
        for path in [r"A:\file", r"b:\file", r"\\?\Z:\file"] {
            assert_eq!(drives.resolve(path, &mut lookup).as_deref(), Some("host"));
        }
        for path in [r"x:\file", r"\\?\C:\file"] {
            assert_eq!(drives.resolve(path, &mut lookup), None);
        }
        assert_eq!(calls, b"ABZXC");
        assert_eq!(drives.mapped(r"A:\Text.txt").as_deref(), Some(r"\\HOST\share\sub\folder\Text.txt"));
        assert_eq!(Drives::default().resolve(r"Z:\file", |_| Some(r"\Device\HarddiskVolume2".into())), None);
    }

    #[test]
    fn missing_ambiguous_and_cyclic_targets_never_count_as_local() {
        for target in [
            None,
            Some(r"\Device\HarddiskVolumeFake"),
            Some(r"\Device\Other\host\share"),
            Some(r"\Device\Mup\;Z:0000"),
            Some(r"\??\Z:\cycle"),
        ] {
            let mut drives = Drives::default();
            let mut calls = 0;
            let result = drives.resolve(r"Z:\file", |_| {
                calls += 1;
                target.map(str::to_owned)
            });
            assert_eq!(result.as_deref(), Some(""));
            assert_eq!(calls, 1);
            assert_eq!(drives.resolve(r"z:\other", |_| unreachable!()), result);
        }
        for (last, expected) in [(r"\??\A:\cycle", Some("")), (r"\Device\HarddiskVolume2", None)] {
            let result = Drives::default().resolve(r"A:\file", |letter| {
                Some(if letter == b'Z' { last.to_owned() } else { format!(r"\??\{}:\folder", char::from(letter + 1)) })
            });
            assert_eq!(result.as_deref(), expected);
        }
    }

    #[cfg(windows)]
    #[test]
    fn system_drive_and_the_optional_ci_mapping() {
        use std::env::{var, VarError};

        let mut drives = Drives::default();
        let system = var("SystemDrive").expect("missing system drive");
        assert!(drives.remote(&format!(r"{system}\")).is_none());

        let (drive, share) = (var("FASTEDIT_TEST_DRIVE"), var("FASTEDIT_TEST_SHARE"));
        if matches!((&drive, &share), (Err(VarError::NotPresent), Err(VarError::NotPresent))) {
            return;
        }
        let share = share.expect("missing test share");
        let drive = drive.expect("missing test drive");
        let server = drives.remote(&share);
        assert!(server.as_deref() == Some("localhost"));
        assert!(drives.remote(&drive) == server);
        let actual = drives.mapped(&format!("{drive}MiXeD.txt")).unwrap();
        assert!(actual.eq_ignore_ascii_case(&format!(r"{share}\MiXeD.txt")));
        assert!(actual.ends_with(r"\MiXeD.txt"));
    }

    #[test]
    fn resolving_drive_roots_never_yields_a_drive_relative_name() {
        let mut drives = Drives::simulated(b'C', r"\Device\HarddiskVolume3");
        drives.set(b'S', r"\??\C:\");
        drives.set(b'T', r"\??\S:\folder");
        for name in [r"C:\", r"\\?\C:\", r"S:\", r"\\?\s:\"] {
            assert_eq!(drives.actual(name).as_deref(), Some(r"C:\"), "{name}");
        }
        assert_eq!(drives.actual(r"S:\item").as_deref(), Some(r"C:\item"));
        assert_eq!(drives.actual(r"T:\").as_deref(), Some(r"C:\folder"));
        assert_eq!(
            drives.actual(r"T:\file").as_deref(),
            Some(r"C:\folder\file")
        );
        assert!(drives.actual(r"S:item").is_none());
    }

    #[test]
    fn a_mapping_cannot_turn_an_unaccepted_request_into_an_accepted_name() {
        let mut d = Drives::simulated(b'Z', r"\Device\Mup\Server\Team");
        assert_eq!(d.mapped(r"Z:\").as_deref(), Some(r"\\Server\Team"));
        assert_eq!(d.mapped(r"Z:\item").as_deref(), Some(r"\\Server\Team\item"));
        for name in [
            r"Z:\item\",
            r"Z:\\",
            r"Z:/item",
            r"\\?\Z:\item",
            r"Z:\a\..\item",
        ] {
            assert!(!fast_protocol::is_path_accepted(name));
            assert!(d.mapped(name).is_none(), "{name}");
        }
    }

    #[test]
    fn local_expansion_cannot_repair_an_invalid_spelling() {
        let mut drives = Drives::simulated(b'C', r"\Device\HarddiskVolume2");
        drives.set(b'S', r"\??\C:\folder");
        assert_eq!(drives.actual(r"c:\item").as_deref(), Some(r"c:\item"));
        for name in [r"C:/item", r"C:\a/b", r"C:\item\", r"S:\item\", r"S:\\", r"C:\NUL", r"S:\item:stream"] {
            assert_eq!(drives.actual(name), None, "{name}");
        }
        for part in ["..", ".", "folder.", "folder ", "aux.txt", "file:stream", "a/b", r"a\\b"] {
            drives.set(b'S', &format!(r"\??\C:\{part}"));
            assert_eq!(drives.actual(r"S:\item"), None, "{part}");
        }
    }

    #[test]
    fn a_mapping_can_end_with_one_separator_but_cannot_hide_empty_parts() {
        let mut drives = Drives::simulated(b'C', r"\Device\HarddiskVolume2");
        for target in [r"\??\C:\", r"\??\C:\folder\", r"\Device\Mup\Host\Share\"] {
            for name in [r"X:\", r"X:\item"] {
                drives.set(b'X', target);
                let expand = |d: &mut Drives| d.actual(name).or_else(|| d.mapped(name));
                assert!(expand(&mut drives).is_some(), "{target}");
                drives.set(b'X', &format!(r"{target}\"));
                assert!(expand(&mut drives).is_none(), "{target}");
            }
        }
    }

    #[test]
    fn nested_substitutions_obey_the_total_utf16_limit_for_local_and_mapped_names() {
        // A slash and 249 three-byte characters per component. Both
        // substitutions together leave room for two final components.
        let piece = format!(r"\{}", "字".repeat(249)).repeat(63);
        let mut drives = Drives::simulated(b'X', &format!(r"\??\Y:{piece}"));
        drives.set(b'Y', &format!(r"\??\Z:{piece}"));
        for (device, root) in [(r"\Device\HarddiskVolume8", "Z:"), (r"\Device\Mup\Host\Share", r"\\Host\Share")] {
            drives.set(b'Z', device);
            let prefix = format!(r"{root}{piece}{piece}\{}\", "字".repeat(249));
            let end = "文".repeat(32_000 - prefix.encode_utf16().count());
            let name = format!(r"X:\{}\{end}", "字".repeat(249));
            let mut expanded = |path: &str| {
                if root.starts_with('\\') { drives.mapped(path) } else { drives.actual(path) }
            };
            assert_eq!(expanded(&name), Some(format!("{prefix}{end}")));
            assert!(expanded(&format!("{name}x")).is_none());
            assert!(expanded(&format!(r"X:{piece}")).is_none());
        }
    }
}
