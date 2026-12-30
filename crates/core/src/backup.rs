//! Unsaved bytes, without file names or file system access. All integers are
//! little-endian. After the magic/version, encoding, document length and base
//! length come either the complete bytes or a sequence of (offset, length)
//! ranges. A missing base or offset is u64::MAX. A missing offset means the
//! added bytes follow the range. CRC-32 covers everything except itself.
//!
//! The caller retains, verifies and indexes the matching base separately.
use crate::session::ENCODINGS;
use crate::encoding::Eol;
use crate::tree::{Format, Part};
use crate::{Enc, Snapshot, Source, SMALL_FILE};
use std::io::{self, Read, Write};
use std::sync::Arc;

const MAGIC: &[u8; 8] = b"FEDIT-P\x01";
// Low five bits are the shared encoding ID. Preserve a CR preference
// even after the last break was deleted, and a literal leading U+FEFF
// even after a full backup flattens the pieces into a new source.
const CR: u8 = 0x40;
const LITERAL: u8 = 0x20;
// A CR that must stay text in a flattened draft or its later delta base.
// Earlier drafts and pending indexes keep autodetection.
const LITERAL_CR: u8 = 0x80;
const ABSENT: u64 = u64::MAX;
// A format limit, independent of future changes to the page cache.
const CHUNK: usize = 256 << 10;
const FIXED: u64 = MAGIC.len() as u64 + 1 + 8 + 8 + 4;
const MAX_OFFSET: u64 = i64::MAX as u64;

/// Limits for a single delta. Restoring allocates only the added bytes,
/// the tree, and a bounded scratch buffer, regardless of the base size.
pub const MAX_ADDED: u64 = 512 << 20;
/// Maximum number of original ranges and added chunks combined.
pub const MAX_PARTS: u64 = 262_144;
/// Maximum payload size including the header, range descriptors and CRC.
pub const MAX_BYTES: u64 = FIXED + MAX_ADDED + 16 * MAX_PARTS;

// Eight successive zero-byte shifts of every byte value. Process a whole
// word at a time when checking a large local copy.
const TABLE: [[u32; 256]; 8] = {
    let mut table = [[0; 256]; 8];
    let mut byte = 0;
    while byte < 256 {
        let mut crc = byte as u32;
        let mut i = 0;
        while i < 64 {
            crc = (crc >> 1) ^ if crc & 1 == 0 { 0 } else { 0xedb8_8320 };
            if i % 8 == 7 {
                table[i / 8][byte] = crc;
            }
            i += 1;
        }
        byte += 1;
    }
    table
};

/// Streaming IEEE CRC-32. Detects accidental damage, not forgery.
#[derive(Default)]
pub struct Checksum(u32);

impl Checksum {
    pub fn update(&mut self, bytes: &[u8]) {
        let mut crc = !self.0;
        let (words, tail) = bytes.as_chunks::<8>();
        for &[a, b, c, d, e, f, g, h] in words {
            let [w, x, y, z] = crc.to_le_bytes();
            crc = TABLE[7][(a ^ w) as usize]
                ^ TABLE[6][(b ^ x) as usize]
                ^ TABLE[5][(c ^ y) as usize]
                ^ TABLE[4][(d ^ z) as usize]
                ^ TABLE[3][e as usize]
                ^ TABLE[2][f as usize]
                ^ TABLE[1][g as usize]
                ^ TABLE[0][h as usize];
        }
        for &b in tail {
            crc = (crc >> 8) ^ TABLE[0][(crc as u8 ^ b) as usize];
        }
        self.0 = !crc;
    }

    pub fn finish(self) -> u32 {
        self.0
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "備份內容不完整或格式錯誤")
}

struct Stream<T> {
    io: T,
    crc: Checksum,
}

impl<W: Write> Stream<W> {
    fn put(&mut self, b: &[u8]) -> io::Result<()> {
        self.io.write_all(b)?;
        self.crc.update(b);
        Ok(())
    }
}

impl<R: Read> Stream<R> {
    fn fill(&mut self, b: &mut [u8]) -> io::Result<()> {
        self.io.read_exact(b)?;
        self.crc.update(b);
        Ok(())
    }

    fn get<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        let mut b = [0; N];
        self.fill(&mut b)?;
        Ok(b)
    }
}

/// Splits and deletions preserve the order of the original file. Never
/// allow a range to replay the same bytes or to overflow the logical size.
#[derive(Default)]
struct Ranges {
    parts: u64,
    added: u64,
    end: u64,
}

impl Ranges {
    fn check(&mut self, off: u64, n: u64, remaining: u64, base: u64, enc: Enc) -> io::Result<()> {
        if self.parts == MAX_PARTS {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("備份片段超過 {MAX_PARTS} 個")));
        }
        self.parts += 1;
        if n == 0 || n > remaining {
            return Err(invalid());
        }
        let unit = enc.unit() as u64;
        if off == ABSENT {
            if n > CHUNK as u64 || !n.is_multiple_of(unit) {
                return Err(invalid());
            }
            self.added += n;
            if self.added > MAX_ADDED {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("備份新增內容超過 {} MiB", MAX_ADDED >> 20),
                ));
            }
        } else {
            let end = off.checked_add(n).ok_or_else(invalid)?;
            if off < self.end || end > base || !off.is_multiple_of(unit) {
                return Err(invalid());
            }
            // Preserve an incomplete final UTF-16 unit present in the file.
            if !end.is_multiple_of(unit) && (end != base || n != remaining) {
                return Err(invalid());
            }
            self.end = end;
        }
        Ok(())
    }
}

/// Validate exactly the ranges the writer emits. A dry run needs neither
/// file reads nor an output buffer, and can stop at every bounded chunk.
fn delta(
    snap: &Snapshot, base: &Source, mut emit: impl FnMut(u64, u64, &[u8]) -> io::Result<()>,
) -> io::Result<()> {
    let mut ranges = Ranges::default();
    let mut remaining = snap.len();
    let mut range = |off: u64, n: u64, added: &[u8]| {
        ranges.check(off, n, remaining, base.len(), snap.enc)?;
        remaining -= n;
        emit(off, n, added)
    };
    for part in snap.parts() {
        match part {
            Part::File(s, off, n) if std::ptr::eq(s.as_ref(), base) => range(off, n, &[])?,
            Part::File(..) => return Err(invalid()),
            Part::Added(mut rest) => {
                // Restored chunks are independently indexed pieces.
                // A Big5 trail, for example, must not become a new lead.
                while !rest.is_empty() {
                    let mut n = CHUNK.min(rest.len());
                    if snap.enc.mbcs() {
                        n = snap.enc.snap(rest, n);
                    }
                    range(ABSENT, n as u64, &rest[..n])?;
                    rest = &rest[n..];
                }
            }
        }
    }
    if remaining != 0 {
        return Err(invalid());
    }
    Ok(())
}

pub(crate) fn check_batch(snap: &Snapshot, check: impl Fn() -> io::Result<()>) -> io::Result<()> {
    if snap.len() <= SMALL_FILE {
        return Ok(());
    }
    let base = snap.base().filter(|s| s.len() <= MAX_OFFSET).ok_or_else(invalid)?;
    delta(snap, base, |_, _, _| check())
}

fn check_breaks(flags: u8, enc: Enc, bytes: &[u8]) -> io::Result<()> {
    if flags & CR != 0 && enc.after_nth_newline(bytes, 1).is_some() {
        return Err(invalid());
    }
    Ok(())
}

/// Only the ambiguous case needs a new flag. Most drafts have a known
/// positive LF count. Unresolved pieces may still contain an LF.
fn needs_literal_cr(snap: &Snapshot) -> io::Result<bool> {
    let count = snap.newlines();
    if count.is_some_and(|n| n > 0) {
        return Ok(false);
    }
    let mut found = false;
    let mut buf = Vec::new();
    for off in (0..snap.len()).step_by(CHUNK) {
        snap.read_into(off, (off + CHUNK as u64).min(snap.len()), &mut buf)?;
        if count.is_none() && snap.enc.after_nth_newline(&buf, 1).is_some() {
            return Ok(false);
        }
        found |= snap.enc.after_nth_break(&buf, 1, true).is_some();
        if found && count == Some(0) {
            break;
        }
    }
    Ok(found)
}

/// Stream a complete small document, or just the edits to `base`. The caller
/// must discard the partial output on any failure.
pub fn write(out: impl Write, snap: &Snapshot, base: Option<&Source>) -> io::Result<()> {
    if base.is_none() && snap.len() > SMALL_FILE {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "大型檔案備份需要本機副本"));
    }
    if snap.len() > MAX_OFFSET || base.is_some_and(|s| s.len() > MAX_OFFSET) {
        return Err(invalid());
    }
    let code = ENCODINGS.iter().position(|&e| e == Some(snap.enc)).ok_or_else(invalid)?;
    let mut flags = match snap.cr_mode() {
        Some(true) => CR,
        Some(false) => {
            let retain = match base {
                Some(s) => s.line_index(snap.enc).is_some_and(|ix| ix.literal_cr),
                None => needs_literal_cr(snap)?,
            };
            if retain { LITERAL_CR } else { 0 }
        }
        _ => 0,
    };
    if (base.is_none() || snap.format().is_some()) && !snap.enc.is_legacy() && snap.signature() == Some(0) {
        let mut head = Vec::new();
        snap.read_into(0, snap.len().min(3), &mut head)?;
        if snap.enc.bom(&head) != 0 {
            flags |= LITERAL;
        }
    }
    // Edits can predate the index. The reader requires a compatible
    // base for CR deltas, even when a later LF lies in a deleted range.
    if let Some(src) = base.filter(|_| flags & CR != 0) {
        let ix = src.line_index(snap.enc).ok_or_else(|| io::Error::new(io::ErrorKind::WouldBlock, "尚未完成換行索引"))?;
        if ix.total != 0 && !ix.cr_only {
            return Err(invalid());
        }
    }
    let mut out = Stream { io: out, crc: Checksum::default() };
    out.put(MAGIC)?;
    out.put(&[code as u8 | flags])?;
    out.put(&snap.len().to_le_bytes())?;
    out.put(&base.map_or(ABSENT, Source::len).to_le_bytes())?;
    if let Some(base) = base {
        delta(snap, base, |off, n, added| {
            check_breaks(flags, snap.enc, added)?;
            out.put(&off.to_le_bytes())?;
            out.put(&n.to_le_bytes())?;
            out.put(added)
        })?;
    } else {
        let mut buf = Vec::new();
        for off in (0..snap.len()).step_by(CHUNK) {
            snap.read_into(off, (off + CHUNK as u64).min(snap.len()), &mut buf)?;
            check_breaks(flags, snap.enc, &buf)?;
            out.put(&buf)?;
        }
    }
    out.io.write_all(&out.crc.finish().to_le_bytes())?;
    out.io.flush()
}

/// Read exactly one payload through EOF. `bytes` includes its checksum.
/// Supply a verified, indexed copy for deltas and no base for full backups.
pub fn read(input: impl Read, bytes: u64, base: Option<Arc<Source>>) -> io::Result<(Snapshot, Arc<Source>)> {
    let parsed = parse(input, bytes, Mode::Restore(base.as_ref()))?;
    let (mut snap, src) = if let Some(src) = parsed.snap.base().cloned() {
        (parsed.snap, src)
    } else {
        let enc = parsed.snap.enc;
        let src = Source::indexed_bytes(parsed.buf, enc, parsed.flags & LITERAL_CR != 0);
        src.line_index(enc).ok_or_else(invalid)?;
        (Snapshot::from_source(src.clone(), enc), src)
    };
    if parsed.flags & (CR | LITERAL) != 0 {
        snap.format = None;
        let ix = src.index().ok_or_else(invalid)?;
        let start = if parsed.flags & LITERAL != 0 {
            let mut head = Vec::new();
            snap.read_into(0, snap.len().min(3), &mut head)?;
            if snap.enc.bom(&head) == 0 {
                return Err(invalid());
            }
            0
        } else {
            snap.signature().ok_or_else(invalid)?
        };
        let eol = if parsed.flags & CR != 0 || ix.cr_only {
            if ix.total != 0 && !ix.cr_only {
                return Err(invalid());
            }
            Eol::Cr
        } else if ix.first_crlf == Some(false) {
            Eol::Lf
        } else {
            Eol::CrLf
        };
        snap.format = Some(Format { start, eol });
    }
    Ok((snap, src))
}

/// Check a complete payload against its session and return the document length.
/// No index, base reads or document-sized allocation. The caller still checks
/// the contents of the base itself.
pub fn verify(input: impl Read, bytes: u64, base_len: Option<u64>, enc: Enc) -> io::Result<u64> {
    Ok(parse(input, bytes, Mode::Verify { base_len, enc })?.len)
}

enum Mode<'a> {
    Restore(Option<&'a Arc<Source>>),
    Verify { base_len: Option<u64>, enc: Enc },
}

struct Parsed {
    flags: u8,
    len: u64,
    // Verification leaves the tree empty and reuses one chunk of scratch space.
    snap: Snapshot,
    buf: Vec<u8>,
}

fn parse(input: impl Read, bytes: u64, mode: Mode<'_>) -> io::Result<Parsed> {
    if !(FIXED..=MAX_BYTES).contains(&bytes) {
        return Err(invalid());
    }
    let mut input = Stream { io: input.take(bytes - 4), crc: Checksum::default() };
    if &input.get()? != MAGIC {
        return Err(invalid());
    }
    let [code] = input.get()?;
    let flags = code & (CR | LITERAL | LITERAL_CR);
    let enc = ENCODINGS.get((code & !flags) as usize).copied().flatten().ok_or_else(invalid)?;
    if (flags & LITERAL != 0 && enc.is_legacy()) || (flags & CR != 0 && flags & LITERAL_CR != 0) {
        return Err(invalid());
    }
    let len = u64::from_le_bytes(input.get()?);
    let original = u64::from_le_bytes(input.get()?);
    let (base_len, source) = match mode {
        Mode::Restore(base) => {
            if base.is_some_and(|s| s.line_index(enc).is_none()) {
                return Err(invalid());
            }
            (base.map(|s| s.len()), base)
        }
        Mode::Verify { base_len, enc: expected } if enc == expected => (base_len, None),
        Mode::Verify { .. } => return Err(invalid()),
    };
    if len > MAX_OFFSET || original != base_len.unwrap_or(ABSENT) {
        return Err(invalid());
    }
    // A fresh copy was indexed without knowing the line mode of the draft
    // it came from. Only a flattened small draft can need this correction.
    let corrected;
    let source = if flags & LITERAL_CR != 0 && base_len.is_some() {
        if original > SMALL_FILE {
            return Err(invalid());
        }
        if let Some(src) = source {
            let ix = src.line_index(enc).ok_or_else(invalid)?;
            if ix.cr_only {
                corrected = src.reindex(enc, &Default::default(), true)?;
                Some(&corrected)
            } else if ix.literal_cr {
                Some(src)
            } else {
                return Err(invalid());
            }
        } else {
            None
        }
    } else {
        source
    };
    let mut buf = Vec::new();
    let mut snap = Snapshot::empty(enc);
    snap.base = source.cloned();
    if flags & CR != 0 {
        // Added pieces must count CR from the very first restored range.
        snap.format = Some(Format { start: 0, eol: Eol::Cr });
    }
    let mut remaining = len;
    if base_len.is_some() {
        if original > MAX_OFFSET || len > original + MAX_ADDED {
            return Err(invalid());
        }
        let mut ranges = Ranges::default();
        while remaining > 0 {
            let off = u64::from_le_bytes(input.get()?);
            let n = u64::from_le_bytes(input.get()?);
            ranges.check(off, n, remaining, original, enc)?;
            if off == ABSENT {
                if n > input.io.limit() {
                    return Err(invalid());
                }
                if buf.capacity() == 0 {
                    let capacity = input.io.limit().min(CHUNK as u64) as usize;
                    buf.try_reserve_exact(capacity).map_err(|_| io::ErrorKind::OutOfMemory)?;
                }
                buf.resize(n as usize, 0);
                input.fill(&mut buf)?;
                check_breaks(flags, enc, &buf)?;
                if source.is_some() {
                    snap.append_part(Part::Added(&buf))?;
                }
            } else if let Some(src) = source {
                snap.append_part(Part::File(src, off, n))?;
            }
            remaining -= n;
        }
    } else {
        if len > SMALL_FILE || len != input.io.limit() {
            return Err(invalid());
        }
        let keep = matches!(mode, Mode::Restore(_));
        let mut has_cr = false;
        let capacity = if keep { len as usize } else { CHUNK.min(len as usize) };
        buf.try_reserve_exact(capacity).map_err(|_| io::ErrorKind::OutOfMemory)?;
        while remaining > 0 {
            let at = if keep { buf.len() } else { 0 };
            let n = CHUNK.min(remaining as usize);
            buf.resize(at + n, 0);
            input.fill(&mut buf[at..])?;
            check_breaks(flags, enc, &buf[at..])?;
            if flags & LITERAL_CR != 0 {
                if enc.after_nth_newline(&buf[at..], 1).is_some() {
                    return Err(invalid());
                }
                has_cr |= enc.after_nth_break(&buf[at..], 1, true).is_some();
            }
            remaining -= n as u64;
        }
        if flags & LITERAL_CR != 0 && !has_cr {
            return Err(invalid());
        }
    }
    if input.io.limit() != 0 {
        return Err(invalid());
    }
    let mut tail = input.io.into_inner();
    let mut crc = [0; 4];
    tail.read_exact(&mut crc)?;
    if input.crc.finish() != u32::from_le_bytes(crc) || tail.take(1).read_to_end(&mut Vec::new())? != 0 {
        return Err(invalid());
    }
    Ok(Parsed { flags, len, snap, buf })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_legacy_inconsistent_snapshot_cannot_be_published_as_a_cr_backup() {
        use crate::source::support::TempFile;
        for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
            let bytes = enc.encode("a\rb").unwrap();
            let path = TempFile::new("old-inconsistent", &bytes);
            let src = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
            let before = Snapshot::from_source(src.clone(), enc);
            let at = enc.unit() as u64;
            // Reproduce the pre-validation tree without using Document's checked edit.
            let (changed, _) = before.replace(at, at, &enc.encode("x\ny").unwrap());
            assert!(src.build_index(enc, 1, &Default::default(), &|_| {}));
            assert!(changed.cr_only());
            for original in [None, Some(src.as_ref())] {
                assert!(write(io::sink(), &changed, original).is_err());
                assert!(write(io::sink(), &before, original).is_ok());
            }
        }
    }

    #[test]
    fn a_cr_delta_rejects_an_unindexed_or_conflicting_base_before_writing() {
        use crate::source::support::TempFile;
        use std::sync::atomic::AtomicBool;
        for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
            let bytes = enc.encode("early\rlate\n").unwrap();
            let path = TempFile::new("cr-delta", &bytes);
            let base = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
            let mut snap = Snapshot::from_source(base.clone(), enc);
            snap.format = Some(Format { start: 0, eol: Eol::Cr });
            let mut data = Vec::new();
            assert!(write(&mut data, &snap, Some(&base)).is_err());
            assert!(data.is_empty());
            assert!(base.build_index(enc, 1, &AtomicBool::new(false), &|_| {}));
            assert!(write(&mut data, &snap, Some(&base)).is_err());
            assert!(data.is_empty());
        }
    }

    #[test]
    fn verification_keeps_only_one_scratch_chunk() {
        let base = Source::from_bytes(vec![b'a'], Enc::Utf8);
        let mut doc = crate::Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
        doc.edit(0, 0, &vec![b'b'; CHUNK - 1], 0, crate::EditKind::Single);
        doc.edit(CHUNK as u64, CHUNK as u64, &vec![b'c'; CHUNK * 3], 0, crate::EditKind::Single);
        for original in [None, Some(base.as_ref())] {
            let mut bytes = Vec::new();
            write(&mut bytes, doc.snapshot(), original).unwrap();
            let mode = Mode::Verify { base_len: original.map(Source::len), enc: Enc::Utf8 };
            let parsed = parse(&bytes[..], bytes.len() as u64, mode).unwrap();
            assert!(parsed.snap.is_empty());
            assert!(parsed.buf.capacity() <= CHUNK);
            assert_eq!(parsed.len, 4 * CHUNK as u64);
        }
    }

    #[test]
    fn exact_limits_are_allowed_but_never_exceeded() {
        let mut r = Ranges::default();
        for _ in 0..MAX_ADDED / CHUNK as u64 {
            r.check(ABSENT, CHUNK as u64, CHUNK as u64, 0, Enc::Utf8).unwrap();
        }
        assert!(r.check(ABSENT, 1, 1, 0, Enc::Utf8).is_err());
        let mut r = Ranges::default();
        for off in 0..MAX_PARTS {
            r.check(off, 1, MAX_PARTS - off, MAX_PARTS, Enc::Utf8).unwrap();
        }
        assert!(r.check(ABSENT, 1, 1, MAX_PARTS, Enc::Utf8).is_err());
    }
}
