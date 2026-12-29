//! A versioned description of the tabs. No file system access, even for UNC names.
//! All integers are little-endian. The header holds the magic and version, total
//! byte count, generation, tab count, active index and recent count. The tabs and
//! recent names follow in order, then CRC-32 of everything before it. The checksum
//! detects damage, not forgery. Check the paths again when actually opening files.
use crate::filelist::path_key;
use crate::shelf::RECENT;
use crate::tabs::{Mark, COLORS};
use crate::Enc;
use std::collections::HashSet;
use std::io;

pub const MAX_BYTES: usize = 8 << 20;
pub const MAX_TABS: usize = 4096;
/// Kept free by every way of opening a file: typing that has to be rescued into
/// a tab of its own adds one without asking.
pub const SPARE_TABS: usize = 64;
const MAX_PATH_UNITS: usize = 32767;
const MAX_OFFSET: u64 = i64::MAX as u64;
// Above this point f32 cannot represent consecutive pixels.
const MAX_X: f32 = 16_777_216.0;
const MAGIC: &[u8; 8] = b"FEDIT-S\x01";
const HEADER: usize = MAGIC.len() + 4 + 8 + 3 * 4;
const CRC: usize = 4;
// Fixed fields and extension flags, a full stamp, both backup IDs and a digest.
const ENTRY_MAX: usize = 40 + 52 + 16 + 16 + 32;

/// Size check for a record. Include the UTF-8 bytes of all tab paths
/// plus 4 bytes and the UTF-8 path bytes for each recent file. The tab
/// headers are reserved here. Counts and path validity are checked separately.
pub fn fits(tabs: usize, path_bytes: usize) -> bool {
    tabs <= MAX_TABS && path_bytes <= MAX_BYTES && HEADER + CRC + path_bytes + tabs * ENTRY_MAX <= MAX_BYTES
}

/// A horizontal scroll position that can be recorded.
pub fn clamp_x(x: f32) -> f32 {
    if x.is_nan() { 0.0 } else { x.clamp(0.0, MAX_X) }
}

// The order on disk is independent of menu order and enum discriminants.
// Shared by the session and backup formats. Keep IDs 0 through 5 unchanged.
// Append new IDs so older readers reject unfamiliar encodings.
pub(crate) const ENCODINGS: [Option<Enc>; 32] = [
    None,
    Some(Enc::Utf8),
    Some(Enc::Utf16Le),
    Some(Enc::Utf16Be),
    Some(Enc::Big5),
    Some(Enc::Gb18030),
    Some(Enc::ShiftJis),
    Some(Enc::EucKr),
    Some(Enc::Windows1250),
    Some(Enc::Windows1251),
    Some(Enc::Windows1252),
    Some(Enc::Windows1253),
    Some(Enc::Windows1254),
    Some(Enc::Windows1255),
    Some(Enc::Windows1256),
    Some(Enc::Windows1257),
    Some(Enc::Windows1258),
    Some(Enc::Iso8859_2),
    Some(Enc::Iso8859_3),
    Some(Enc::Iso8859_4),
    Some(Enc::Iso8859_5),
    Some(Enc::Iso8859_6),
    Some(Enc::Iso8859_7),
    Some(Enc::Iso8859_8),
    Some(Enc::Iso8859_13),
    Some(Enc::Iso8859_14),
    Some(Enc::Iso8859_15),
    Some(Enc::Koi8R),
    Some(Enc::Koi8U),
    Some(Enc::MacCyrillic),
    Some(Enc::Oem866),
    Some(Enc::Windows874),
];
const PINNED: u8 = 1;
const CRLF: u8 = 2;
const STAMP: u8 = 4;
const ENCRYPTED: u8 = 8;
const BACKUP: u8 = 16;
const DIGEST: u8 = 32;
const EXTENDED: u8 = 64;
const IDENTITY: u8 = 1;
const CONFIRM: u8 = 2;
const LOCAL_ONLY: u8 = 4;
const PREVIOUS_BACKUP: u8 = 8;
const ENCRYPT_NEXT: u8 = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileState {
    pub len: u64,
    pub modified: u64,
    pub id: (u32, u64),
    /// Full FILE_ID_INFO. Older records have only the legacy id.
    pub identity: Option<(u64, [u8; 16])>,
    pub encrypted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Entry {
    pub path: Option<String>,
    /// A detached draft can still require the original file's encryption.
    pub stamp: Option<FileState>,
    /// None for a file that hasn't been opened yet.
    pub enc: Option<Enc>,
    pub top: u64,
    pub caret: u64,
    pub anchor: u64,
    pub x: f32,
    pub crlf: bool,
    pub mark: Mark,
    pub untitled: u32,
    /// Opaque identifier, never an arbitrary backup path.
    pub backup: Option<[u8; 16]>,
    /// Only a hint for checking the next draft before retiring an older
    /// session. Never resolve it to a file or treat it as a live reference.
    pub previous_backup: Option<[u8; 16]>,
    /// The referenced draft predates an EFS requirement. Read it under
    /// its original rules, but protect its contents from now on.
    pub encrypt_next: bool,
    pub digest: Option<[u8; 32]>,
    /// For example a move where the original bytes could no longer be checked.
    pub confirm_original: bool,
    /// Never turn a path accepted as local into an unattended network access.
    pub local_only: bool,
}

impl Entry {
    fn extensions(&self) -> u8 {
        let mut bits = 0;
        if self.stamp.is_some_and(|s| s.identity.is_some()) {
            bits |= IDENTITY;
        }
        if self.confirm_original {
            bits |= CONFIRM;
        }
        if self.previous_backup.is_some() {
            bits |= PREVIOUS_BACKUP;
        }
        if self.encrypt_next {
            bits |= ENCRYPT_NEXT;
        }
        if self.local_only {
            bits |= LOCAL_ONLY;
        }
        bits
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Session {
    pub tabs: Vec<Entry>,
    pub active: usize,
    pub recent: Vec<String>,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "工作階段檔內容不完整或格式錯誤")
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = crate::backup::Checksum::default();
    crc.update(data);
    crc.finish()
}

// DOS devices are reserved even before a dot, including the superscript forms.
fn component(name: &str) -> bool {
    if name.is_empty()
        || name.ends_with([' ', '.'])
        || name.encode_utf16().count() > 255
        || name.chars().any(|c| c < ' ' || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return false;
    }
    let stem = name.split_once('.').map_or(name, |(stem, _)| stem).trim_end_matches(' ').to_ascii_uppercase();
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$") {
        return false;
    }
    let number = stem.strip_prefix("COM").or_else(|| stem.strip_prefix("LPT"));
    !matches!(number, Some("0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
}

/// Whether a name can be written into a record: every condition the record puts
/// on a single path. What passes is always a file on a disk or a share.
pub fn recordable(path: &str) -> bool {
    if path.len() > 3 * MAX_PATH_UNITS || path.encode_utf16().count() > MAX_PATH_UNITS {
        return false;
    }
    let plain = path.replace('/', "\\");
    let (root, network) = if let Some(rest) = plain.strip_prefix(r"\\?\") {
        // Extended-length paths don't accept a slash as a separator.
        if path.contains('/') {
            return false;
        }
        match rest.strip_prefix(r"UNC\") {
            Some(share) => (share, true),
            None => (rest, false),
        }
    } else if let Some(share) = plain.strip_prefix(r"\\") {
        (share, true)
    } else {
        (plain.as_str(), false)
    };
    let mut parts = root.split('\\');
    if network {
        let (Some(host), Some(share)) = (parts.next(), parts.next()) else { return false };
        if !component(host) || !component(share) || ["pipe", "mailslot", "ipc$"].iter().any(|s| share.eq_ignore_ascii_case(s)) {
            return false;
        }
    } else if !matches!(parts.next().map(str::as_bytes), Some([letter, b':']) if letter.is_ascii_alphabetic()) {
        return false;
    }
    parts.next().is_some_and(component) && parts.all(component)
}

fn check_counts(tabs: usize, active: usize, recent: usize) -> io::Result<()> {
    if tabs > MAX_TABS || active >= tabs.max(1) || recent > RECENT {
        return Err(invalid());
    }
    Ok(())
}

impl Session {
    /// The same invariants apply on both sides. Bound the sum before allocating
    /// the output or retaining duplicate keys for the next path.
    fn checked_size(&self) -> io::Result<usize> {
        check_counts(self.tabs.len(), self.active, self.recent.len())?;
        let mut size = HEADER + CRC;
        let mut files = HashSet::new();
        let mut backups = HashSet::new();
        let mut unpinned = false;
        for (i, entry) in self.tabs.iter().enumerate() {
            let problem = |why: &str| io::Error::new(io::ErrorKind::InvalidData, format!(
                "工作階段第 {} 個頁籤的{why}無效", i + 1
            ));
            if entry.mark.pinned && unpinned || entry.mark.color > COLORS || !(0.0..=MAX_X).contains(&entry.x) {
                return Err(problem("釘選、標色或捲動位置"));
            }
            unpinned |= !entry.mark.pinned;
            if entry.encrypt_next
                && (entry.backup.is_none()
                    || entry.stamp.is_some_and(|s| s.encrypted)
                    || (entry.path.is_some() && !entry.confirm_original))
            {
                return Err(problem("加密保護設定"));
            }
            // A backup can contain more bytes than the original file.
            let len = entry.stamp.map_or(0, |s| s.len);
            let limit = if entry.backup.is_some() { MAX_OFFSET } else { len };
            if len > MAX_OFFSET || entry.top.max(entry.caret).max(entry.anchor) > limit {
                return Err(problem("檔案大小或游標位置"));
            }
            size += usize::from(entry.extensions() != 0);
            if let Some(stamp) = entry.stamp {
                size += 8 + 8 + 4 + 8;
                if let Some((volume, id)) = stamp.identity {
                    if volume == 0 || volume == u64::MAX || id == [0; 16] || id == [0xff; 16] {
                        return Err(problem("檔案識別碼"));
                    }
                    size += 8 + 16;
                }
            }
            if let Some(id) = entry.backup {
                if !backups.insert(id) {
                    return Err(problem("草稿引用"));
                }
                size += 16;
            } else if entry.path.is_none() {
                return Err(problem("檔案或草稿記錄"));
            }
            if let Some(previous) = entry.previous_backup {
                if entry.backup.is_none_or(|id| id == previous) {
                    return Err(problem("前一份草稿引用"));
                }
                size += 16;
            }
            if entry.digest.is_some() {
                size += 32;
            }
            // Flags, encoding, colour, untitled number, offsets, x and path length.
            size += 3 + 4 + 3 * 8 + 4 + 4;
            if let Some(path) = &entry.path {
                if !recordable(path) || !files.insert(path_key(path)) {
                    return Err(problem("檔案路徑或重複記錄"));
                }
                size += path.len();
            }
            if size > MAX_BYTES {
                return Err(problem("累計記錄大小"));
            }
        }
        // An open tab may of course also be a recently opened file.
        files.clear();
        for path in &self.recent {
            if !recordable(path) || !files.insert(path_key(path)) {
                return Err(invalid());
            }
            size += 4 + path.len();
            if size > MAX_BYTES {
                return Err(invalid());
            }
        }
        Ok(size)
    }

    pub fn encode(&self) -> io::Result<Vec<u8>> {
        self.encode_generation(0)
    }

    pub fn encode_generation(&self, generation: u64) -> io::Result<Vec<u8>> {
        let size = self.checked_size()?;
        let mut out = Vec::with_capacity(size);
        out.extend(MAGIC);
        out.extend((size as u32).to_le_bytes());
        out.extend(generation.to_le_bytes());
        for count in [self.tabs.len(), self.active, self.recent.len()] {
            out.extend((count as u32).to_le_bytes());
        }
        for entry in &self.tabs {
            let mut flags = 0;
            if entry.mark.pinned {
                flags |= PINNED;
            }
            if entry.crlf {
                flags |= CRLF;
            }
            if let Some(stamp) = entry.stamp {
                flags |= STAMP;
                if stamp.encrypted {
                    flags |= ENCRYPTED;
                }
            }
            let extensions = entry.extensions();
            if extensions != 0 {
                flags |= EXTENDED;
            }
            if entry.backup.is_some() {
                flags |= BACKUP;
            }
            if entry.digest.is_some() {
                flags |= DIGEST;
            }
            let enc = ENCODINGS.iter().position(|&enc| enc == entry.enc).ok_or_else(invalid)?;
            out.extend([flags, enc as u8, entry.mark.color]);
            if extensions != 0 {
                out.push(extensions);
            }
            out.extend(entry.untitled.to_le_bytes());
            for n in [entry.top, entry.caret, entry.anchor] {
                out.extend(n.to_le_bytes());
            }
            out.extend(entry.x.to_le_bytes());
            write_path(&mut out, entry.path.as_deref().unwrap_or_default());
            if let Some(stamp) = entry.stamp {
                out.extend(stamp.len.to_le_bytes());
                out.extend(stamp.modified.to_le_bytes());
                out.extend(stamp.id.0.to_le_bytes());
                out.extend(stamp.id.1.to_le_bytes());
                if let Some((volume, id)) = stamp.identity {
                    out.extend(volume.to_le_bytes());
                    out.extend(id);
                }
            }
            if let Some(id) = entry.backup {
                out.extend(id);
            }
            if let Some(previous) = entry.previous_backup {
                out.extend(previous);
            }
            if let Some(digest) = entry.digest {
                out.extend(digest);
            }
        }
        for path in &self.recent {
            write_path(&mut out, path);
        }
        out.extend(crc32(&out).to_le_bytes());
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        Self::decode_generation(bytes).map(|(_, session)| session)
    }

    pub fn decode_generation(bytes: &[u8]) -> io::Result<(u64, Self)> {
        if !(HEADER + CRC..=MAX_BYTES).contains(&bytes.len()) {
            return Err(invalid());
        }
        let (body, checksum) = bytes.split_last_chunk::<CRC>().ok_or_else(invalid)?;
        let mut input = Reader(body);
        if input.take::<8>()? != *MAGIC || input.u32()? as usize != bytes.len() || crc32(body) != u32::from_le_bytes(*checksum) {
            return Err(invalid());
        }
        let generation = input.u64()?;
        let (count, active, recent) = (input.u32()? as usize, input.u32()? as usize, input.u32()? as usize);
        check_counts(count, active, recent)?;
        let tabs = (0..count).map(|_| input.entry()).collect::<io::Result<_>>()?;
        let recent = (0..recent).map(|_| input.path()).collect::<io::Result<_>>()?;
        let session = Self { tabs, active, recent };
        if !input.0.is_empty() || session.checked_size().map_err(|_| invalid())? != bytes.len() {
            return Err(invalid());
        }
        Ok((generation, session))
    }
}

fn write_path(out: &mut Vec<u8>, path: &str) {
    out.extend((path.len() as u32).to_le_bytes());
    out.extend(path.as_bytes());
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn take<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let (bytes, rest) = self.0.split_first_chunk().ok_or_else(invalid)?;
        self.0 = rest;
        Ok(*bytes)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.take()?))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.take()?))
    }

    fn path(&mut self) -> io::Result<String> {
        let len = self.u32()? as usize;
        if len > 3 * MAX_PATH_UNITS {
            return Err(invalid());
        }
        let (name, rest) = self.0.split_at_checked(len).ok_or_else(invalid)?;
        self.0 = rest;
        Ok(std::str::from_utf8(name).map_err(|_| invalid())?.to_owned())
    }

    fn entry(&mut self) -> io::Result<Entry> {
        let [flags, enc, color] = self.take()?;
        let has = |bit| flags & bit != 0;
        if has(!(PINNED | CRLF | STAMP | ENCRYPTED | BACKUP | DIGEST | EXTENDED)) || has(ENCRYPTED) && !has(STAMP) {
            return Err(invalid());
        }
        let extensions = if has(EXTENDED) {
            let [bits] = self.take()?;
            if bits == 0
                || bits & !(IDENTITY | CONFIRM | LOCAL_ONLY | PREVIOUS_BACKUP | ENCRYPT_NEXT) != 0
                || (bits & IDENTITY != 0 && !has(STAMP))
                || (bits & PREVIOUS_BACKUP != 0 && !has(BACKUP))
            {
                return Err(invalid());
            }
            bits
        } else {
            0
        };
        let enc = *ENCODINGS.get(enc as usize).ok_or_else(invalid)?;
        let untitled = self.u32()?;
        let (top, caret, anchor) = (self.u64()?, self.u64()?, self.u64()?);
        let x = f32::from_le_bytes(self.take()?);
        let path = self.path()?;
        let stamp = if has(STAMP) {
            Some(FileState {
                len: self.u64()?,
                modified: self.u64()?,
                id: (self.u32()?, self.u64()?),
                identity: if extensions & IDENTITY != 0 { Some((self.u64()?, self.take()?)) } else { None },
                encrypted: has(ENCRYPTED),
            })
        } else {
            None
        };
        Ok(Entry {
            path: (!path.is_empty()).then_some(path),
            stamp,
            enc,
            top,
            caret,
            anchor,
            x,
            crlf: has(CRLF),
            mark: Mark { pinned: has(PINNED), color },
            untitled,
            backup: has(BACKUP).then(|| self.take()).transpose()?,
            previous_backup: (extensions & PREVIOUS_BACKUP != 0).then(|| self.take()).transpose()?,
            encrypt_next: extensions & ENCRYPT_NEXT != 0,
            digest: has(DIGEST).then(|| self.take()).transpose()?,
            confirm_original: extensions & CONFIRM != 0,
            local_only: extensions & LOCAL_ONLY != 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Exercise validation past the checksum, even for a validly framed prefix.
    fn reseal(mut body: Vec<u8>) -> Vec<u8> {
        let size = (body.len() + CRC) as u32;
        body[8..12].copy_from_slice(&size.to_le_bytes());
        body.extend(crc32(&body).to_le_bytes());
        body
    }

    #[test]
    fn damaged_bytes_and_truncated_records_are_never_partial_successes() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        let tab = Entry {
            path: Some(r"C:\a".into()),
            stamp: Some(FileState::default()),
            backup: Some([4; 16]),
            digest: Some([8; 32]),
            ..Entry::default()
        };
        let session = Session { tabs: vec![tab], active: 0, recent: vec![r"C:\b".into()] };
        let bytes = session.encode_generation(7).unwrap();
        assert_eq!(Session::decode_generation(&bytes).unwrap(), (7, session));
        for i in 0..bytes.len() {
            assert!(Session::decode(&bytes[..i]).is_err());
            let mut broken = bytes.clone();
            broken[i] ^= 1;
            assert!(Session::decode(&broken).is_err(), "byte {i}");
        }
        let body = &bytes[..bytes.len() - CRC];
        for i in HEADER..body.len() {
            assert!(Session::decode(&reseal(body[..i].to_vec())).is_err(), "length {i}");
        }
        let mut extra = body.to_vec();
        extra.push(0);
        assert!(Session::decode(&reseal(extra)).is_err());
    }

    #[test]
    fn a_deferred_encryption_upgrade_requires_a_draft_and_stays_separate_from_its_stamp() {
        let mut tab = Entry {
            path: Some(r"D:\file.txt".into()),
            stamp: Some(FileState::default()),
            backup: Some([7; 16]),
            confirm_original: true,
            ..Entry::default()
        };
        let encode = |tab: &Entry| Session { tabs: vec![tab.clone()], ..Session::default() }.encode().unwrap();
        let original = encode(&tab);
        let mut body = original[..original.len() - CRC].to_vec();
        // A new extension does not reinterpret the old ENCRYPTED bit.
        body[HEADER + 3] |= 16;
        let upgraded = reseal(body.clone());
        let mut decoded = Session::decode(&upgraded).unwrap();
        assert_ne!(decoded.tabs[0], tab);
        assert_eq!(decoded.tabs[0].stamp, tab.stamp);
        assert_eq!(decoded.encode().unwrap(), upgraded);
        assert_eq!(encode(&Session::decode(&original).unwrap().tabs[0]), original);
        decoded.tabs[0].confirm_original = false;
        assert!(decoded.encode().is_err());
        decoded.tabs[0].path = None;
        let detached = decoded.encode().unwrap();
        assert_eq!(Session::decode(&detached).unwrap(), decoded);
        body[HEADER] |= ENCRYPTED;
        assert!(Session::decode(&reseal(body)).is_err());
        tab.backup = None;
        let file = encode(&tab);
        let mut body = file[..file.len() - CRC].to_vec();
        body[HEADER + 3] |= 16;
        assert!(Session::decode(&reseal(body)).is_err());
    }

    #[test]
    fn predecessor_is_optional_bounded_and_never_the_current_draft() {
        let mut tab = Entry { path: Some(r"D:\moved.txt".into()), backup: Some([2; 16]), ..Entry::default() };
        let encode = |e: &Entry| Session { tabs: vec![e.clone()], ..Session::default() }.encode();
        let old = encode(&tab).unwrap();
        assert_eq!(Session::decode(&old).unwrap().tabs, [tab.clone()]);
        tab.previous_backup = Some([1; 16]);
        let bytes = encode(&tab).unwrap();
        assert_eq!(bytes.len(), old.len() + 1 + 16);
        assert_eq!(Session::decode(&bytes).unwrap().tabs, [tab.clone()]);
        let mut body = bytes[..bytes.len() - CRC].to_vec();
        let previous = body.len() - 16;
        body[previous..].fill(2);
        assert!(Session::decode(&reseal(body.clone())).is_err());
        for n in previous..body.len() {
            assert!(Session::decode(&reseal(body[..n].to_vec())).is_err());
        }
        tab.previous_backup = tab.backup;
        assert!(encode(&tab).is_err());
        tab.backup = None;
        assert!(encode(&tab).is_err());
    }

    #[test]
    fn a_valid_checksum_does_not_make_record_fields_trustworthy() {
        let tab = Entry { path: Some(r"C:\abc.txt".into()), ..Entry::default() };
        let session = Session { tabs: vec![tab], active: 0, recent: vec![] };
        let bytes = session.encode().unwrap();
        let changes: &[(usize, &[u8])] = &[
            (7, &[2]),                             // version
            (20, &u32::MAX.to_le_bytes()),         // tab count
            (24, &[1]),                            // active
            (28, &u32::MAX.to_le_bytes()),         // recent count
            (HEADER, &[0x80]),                     // unknown flag
            (HEADER, &[ENCRYPTED]),                // encryption without a stamp
            (HEADER, &[EXTENDED, 0, 0, 0]),        // empty extension
            (HEADER, &[EXTENDED, 0, 0, 0x80]),     // reserved extension
            (HEADER, &[EXTENDED, 0, 0, IDENTITY]), // identity without stamp
            (HEADER, &[EXTENDED, 0, 0, PREVIOUS_BACKUP]), // predecessor without a draft
            (HEADER + 1, &[0xff]),                 // encoding
            (HEADER + 2, &[6]),                    // colour
            (HEADER + 31, &f32::NAN.to_le_bytes()),
            (HEADER + 35, &u32::MAX.to_le_bytes()), // path length
            (HEADER + 39, &[0xff]),                 // invalid UTF-8
            (HEADER + 42, b"NUL"),
            (HEADER + 42, &[0]),
        ];
        for &(at, value) in changes {
            let mut body = bytes[..bytes.len() - CRC].to_vec();
            body[at..at + value.len()].copy_from_slice(value);
            assert!(Session::decode(&reseal(body)).is_err(), "field at {at}");
        }
    }
}

#[cfg(test)]
mod bounds {
    use super::*;

    #[test]
    fn a_recordable_name_is_exactly_one_the_record_takes() {
        let long = format!(r"C:\{}", "a".repeat(256));
        for (path, fits) in [
            (r"C:\dir\file.txt", true),
            (r"\\server\share\file", true),
            (r"\\?\C:\dir\file", true),
            (r"\\?\C:\dir\ends.", false),
            (r"\\?\C:\dir\ends ", false),
            (r"C:\dir\aux.txt", false),
            (r"C:\dir\file:stream", false),
            (r"\\server\pipe\name", false),
            (r"C:\", false),
            (r"relative\file", false),
            (long.as_str(), false),
        ] {
            assert_eq!(recordable(path), fits, "{path}");
            let entry = Entry { path: Some(path.into()), ..Entry::default() };
            assert_eq!(Session { tabs: vec![entry], ..Session::default() }.encode().is_ok(), fits, "{path}");
            assert_eq!(Session { recent: vec![path.into()], ..Session::default() }.encode().is_ok(), fits, "{path}");
        }
    }

    #[test]
    fn the_room_estimate_covers_the_largest_entry_and_the_offset_is_recordable() {
        let path = r"C:\a".to_string();
        let entry = Entry {
            path: Some(path.clone()),
            stamp: Some(FileState { identity: Some((1, [1; 16])), ..FileState::default() }),
            backup: Some([1; 16]),
            previous_backup: Some([2; 16]),
            digest: Some([3; 32]),
            x: clamp_x(f32::INFINITY),
            ..Entry::default()
        };
        let size = Session { tabs: vec![entry], ..Session::default() }.encode().unwrap().len();
        assert_eq!(size, HEADER + CRC + path.len() + ENTRY_MAX);
        assert!(fits(MAX_TABS, 0) && !fits(MAX_TABS + 1, 0));
        assert!(!fits(1, MAX_BYTES) && !fits(1, usize::MAX));
        for (given, kept) in [(f32::NAN, 0.0), (-1.0, 0.0), (7.5, 7.5), (1e30, MAX_X)] {
            assert_eq!(clamp_x(given), kept);
        }
    }
}
