//! Strict streaming conversion. The display decoder may substitute missing
//! characters, so it cannot be used to rewrite a document.
pub use crate::encoding::Eol;
use crate::{Enc, Snapshot};
use encoding_rs::{DecoderResult, EncoderResult};
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

const BLOCK: usize = 64 * 1024;
const SAMPLES_PER_KIND: u64 = 4;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Encoding { enc: Enc, bom: bool },
    Newlines(Eol),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    Invalid,
    Unmappable(char),
    Irreversible,
    Big5Extension(u16),
}

impl ProblemKind {
    pub fn description(self) -> &'static str {
        match self {
            Self::Invalid => "無法辨識原始位元組",
            Self::Unmappable(_) => "新編碼無法表示此字元",
            Self::Irreversible => "轉回後無法還原原始內容",
            Self::Big5Extension(_) => "可能是 Big5 造字或擴充字",
        }
    }
}

impl fmt::Display for ProblemKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.description())?;
        match *self {
            Self::Unmappable(c) => write!(f, "（U+{:04X}）", c as u32),
            Self::Big5Extension(code) => write!(f, "（{code:04X}）"),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Problem {
    /// Absolute byte offset in the original snapshot, including its BOM.
    pub offset: u64,
    pub kind: ProblemKind,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// New byte offsets of the view, caret and anchor. Like `bytes`, only
    /// meaningful when there were no errors.
    pub positions: [u64; 3],
    pub bytes: u64,
    /// Includes a change of encoding even for a document containing only ASCII.
    pub changed: bool,
    pub errors: u64,
    pub invalid: u64,
    pub unmappable: u64,
    pub irreversible: u64,
    pub warnings: u64,
    /// Keep examples of every kind even if one kind occurs millions of times.
    pub samples: Vec<Problem>,
    /// Counts in the input, each CRLF counted once.
    pub crlf: u64,
    pub lf: u64,
    pub cr: u64,
}

impl Report {
    pub fn mixed(&self) -> bool {
        [self.crlf, self.lf, self.cr].into_iter().filter(|&n| n != 0).count() > 1
    }

    fn record(&mut self, offset: u64, kind: ProblemKind) {
        let count = match kind {
            ProblemKind::Invalid => &mut self.invalid,
            ProblemKind::Unmappable(_) => &mut self.unmappable,
            ProblemKind::Irreversible => &mut self.irreversible,
            ProblemKind::Big5Extension(_) => &mut self.warnings,
        };
        *count += 1;
        if *count <= SAMPLES_PER_KIND {
            self.samples.push(Problem { offset, kind });
        }
        self.errors = self.invalid + self.unmappable + self.irreversible;
    }

    fn big5(&mut self, offset: u64, bytes: &[u8]) {
        // User-defined planes, the gap between the two Hanzi planes,
        // additional symbols and the ETen extensions at the end of plane 2.
        if let &[hi, lo] = bytes {
            let code = u16::from_be_bytes([hi, lo]);
            if matches!(code, 0x8140..=0xA0FE | 0xA3C0..=0xA3FE | 0xC6A1..=0xC8FE | 0xF9D6..=0xFEFE) {
                self.record(offset, ProblemKind::Big5Extension(code));
            }
        }
    }
}

// Each call covers a single complete input character. Big5 can decode to
// two scalars. Scratch space holds either that pair or one astral character.
fn decode<'a>(enc: Enc, bytes: &'a [u8], buf: &'a mut [u8; 8]) -> Option<&'a str> {
    match enc {
        Enc::Utf8 => std::str::from_utf8(bytes).ok(),
        Enc::Utf16Le | Enc::Utf16Be => {
            let units = bytes.chunks_exact(2).map(|b| {
                if enc == Enc::Utf16Le {
                    u16::from_le_bytes([b[0], b[1]])
                } else {
                    u16::from_be_bytes([b[0], b[1]])
                }
            });
            Some(char::decode_utf16(units).next()?.ok()?.encode_utf8(buf))
        }
        _ => {
            let mut decoder = enc.rs().new_decoder_without_bom_handling();
            let (result, read, n) = decoder.decode_to_utf8_without_replacement(bytes, buf, true);
            if result != DecoderResult::InputEmpty || read != bytes.len() || n == 0 {
                return None;
            }
            std::str::from_utf8(&buf[..n]).ok()
        }
    }
}

fn encode<'a>(enc: Enc, text: &str, buf: &'a mut [u8; 8]) -> Result<&'a [u8], ProblemKind> {
    match enc {
        Enc::Utf8 => {
            buf[..text.len()].copy_from_slice(text.as_bytes());
            Ok(&buf[..text.len()])
        }
        Enc::Utf16Le | Enc::Utf16Be => {
            let mut n = 0;
            for u in text.encode_utf16() {
                let bytes = if enc == Enc::Utf16Le { u.to_le_bytes() } else { u.to_be_bytes() };
                buf[n..n + 2].copy_from_slice(&bytes);
                n += 2;
            }
            Ok(&buf[..n])
        }
        _ => {
            let mut encoder = enc.rs().new_encoder();
            match encoder.encode_from_utf8_without_replacement(text, buf, true) {
                (EncoderResult::InputEmpty, read, n) if read == text.len() => Ok(&buf[..n]),
                (EncoderResult::Unmappable(c), ..) => Err(ProblemKind::Unmappable(c)),
                _ => Err(ProblemKind::Irreversible),
            }
        }
    }
}

fn character<'a>(from: Enc, target: Target, raw: &'a [u8], first: bool, buf: &'a mut [u8; 8]) -> Result<&'a [u8], ProblemKind> {
    let mut utf8 = [0; 8];
    let text = decode(from, raw, &mut utf8).ok_or(ProblemKind::Invalid)?;
    let Target::Encoding { enc, bom } = target else {
        // Preserve even non-canonical byte spellings during a newline edit.
        return Ok(raw);
    };
    // Valid Unicode encodings have a unique representation. Legacy codecs
    // can have aliases, so verify both legs of the round trip.
    if from.is_legacy() && encode(from, text, &mut [0; 8]) != Ok(raw) {
        return Err(ProblemKind::Irreversible);
    }
    let bytes = encode(enc, text, buf)?;
    if enc.is_legacy() && decode(enc, bytes, &mut [0; 8]) != Some(text) {
        return Err(ProblemKind::Irreversible);
    }
    // A leading U+FEFF would be lost as a signature on reopen. In UTF-16
    // U+FFFE would additionally reverse the detected byte order.
    if first && !bom && (enc.bom(bytes) != 0 || (enc.unit() == 2 && text == "\u{fffe}")) {
        return Err(ProblemKind::Irreversible);
    }
    Ok(bytes)
}

fn check(cancel: &AtomicBool) -> io::Result<()> {
    if cancel.load(Ordering::Relaxed) {
        Err(io::ErrorKind::Interrupted.into())
    } else {
        Ok(())
    }
}

// A writer may signal cancellation as Interrupted. Write::write_all would
// retry that signal indefinitely without checking the cancellation flag.
fn write_block(out: &mut impl Write, mut bytes: &[u8], cancel: &AtomicBool) -> io::Result<()> {
    while !bytes.is_empty() {
        check(cancel)?;
        match out.write(bytes) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => bytes = &bytes[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Run once with `io::sink()` to inspect the entire snapshot. Only publish a
/// second pass's private output after checking its own report and write status.
/// On cancellation, I/O failure or any reported error discard the output.
pub fn convert(
    s: &Snapshot,
    target: Target,
    mut positions: [u64; 3],
    out: &mut impl Write,
    cancel: &AtomicBool,
) -> io::Result<Report> {
    check(cancel)?;
    let from = s.enc;
    let to = match target {
        Target::Encoding { enc, .. } => enc,
        Target::Newlines(_) => from,
    };
    let mut r = Report::default();
    let mut input = Vec::with_capacity(BLOCK + 3);
    let mut output = Vec::with_capacity(2 * BLOCK + 16);
    let mut base = 0u64;
    let mut next = 0;
    loop {
        check(cancel)?;
        // Three lookahead bytes cover a four-byte character or UTF-16 CRLF.
        // Resume at the first byte we did not consume.
        let end = s.len().min(base.saturating_add(BLOCK as u64 + 3));
        s.read_into(base, end, &mut input)?;
        let stop = if end == s.len() { input.len() } else { BLOCK };
        output.clear();
        let mut i = 0;
        if base == 0 {
            i = s.signature().ok_or_else(|| io::Error::other("原始內容尚未完成檢查"))? as usize;
            let detected = from.bom(&input);
            if i != 0 && detected != i {
                return Err(io::Error::other("原始檔頭已變更，未轉換"));
            }
            if i != detected && matches!(target, Target::Newlines(_)) {
                // The next source would treat a text character as its BOM.
                r.record(0, ProblemKind::Irreversible);
            }
            let prefix = match target {
                Target::Newlines(_) => &input[..i],
                Target::Encoding { bom: false, .. } => &[][..],
                Target::Encoding { bom: true, .. } => match to {
                    Enc::Utf8 => &b"\xEF\xBB\xBF"[..],
                    Enc::Utf16Le => &b"\xFF\xFE"[..],
                    Enc::Utf16Be => &b"\xFE\xFF"[..],
                    _ => return Err(io::ErrorKind::InvalidInput.into()),
                },
            };
            r.changed = from != to || i != prefix.len();
            output.extend_from_slice(prefix);
            positions = positions.map(|p| p.clamp(i as u64, s.len()));
            next = *positions.iter().min().unwrap();
        }
        let first_text = i;
        while i < stop {
            let b = &input[i..];
            let at = base + i as u64;
            let before = output.len();
            let mut stride = 0;
            if let Some(eol) = Eol::at(from, b) {
                match eol {
                    Eol::CrLf => r.crlf += 1,
                    Eol::Lf => r.lf += 1,
                    Eol::Cr => r.cr += 1,
                }
                let new = if let Target::Newlines(e) = target { e } else { eol };
                r.changed |= new != eol;
                output.extend_from_slice(new.bytes(to));
                i += eol.bytes(from).len();
            } else if from.unit() == 1 && b[0].is_ascii() {
                // Long ASCII runs need no codec calls or per-character maps.
                let n = b.iter().take_while(|&&c| c.is_ascii() && c != b'\r' && c != b'\n').count();
                match to {
                    Enc::Utf16Le => output.extend(b[..n].iter().flat_map(|&c| [c, 0])),
                    Enc::Utf16Be => output.extend(b[..n].iter().flat_map(|&c| [0, c])),
                    _ => output.extend_from_slice(&b[..n]),
                }
                stride = to.unit() as u64;
                i += n;
            } else {
                let (n, valid) = from.char_len(b);
                let raw = &b[..n];
                if from == Enc::Big5 {
                    r.big5(at, raw);
                }
                let mut buf = [0; 8];
                let result = if valid {
                    character(from, target, raw, base == 0 && i == first_text, &mut buf)
                } else {
                    Err(ProblemKind::Invalid)
                };
                match result {
                    Ok(bytes) => {
                        if to == Enc::Big5 && from != Enc::Big5 {
                            r.big5(at, bytes);
                        }
                        output.extend_from_slice(bytes);
                    }
                    Err(kind) => r.record(at, kind),
                }
                i += n;
            }
            // Round down inside a character or CRLF. The ASCII fast path
            // covers several characters, each of the same destination width.
            if next < base + i as u64 {
                for (j, p) in positions.iter_mut().enumerate() {
                    if *p < base + i as u64 {
                        let off = before as u64 + (*p - at) * stride;
                        r.positions[j] = r.bytes.saturating_add(off);
                        *p = u64::MAX;
                    }
                }
                next = *positions.iter().min().unwrap();
            }
        }
        check(cancel)?;
        // On reopen, detection looks at all three Unicode signatures,
        // even for a legacy destination. Several individually reversible
        // characters can form one signature across their byte boundaries.
        if base == 0 && r.errors == 0 && matches!(target, Target::Encoding { bom: false, .. })
            && [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be].iter().any(|enc| enc.bom(&output) != 0)
        {
            r.record(first_text as u64, ProblemKind::Irreversible);
        }
        r.bytes = r.bytes.checked_add(output.len() as u64).ok_or(io::ErrorKind::FileTooLarge)?;
        if r.errors == 0 {
            write_block(out, &output, cancel)?;
        }
        base += i as u64;
        if base == s.len() {
            break;
        }
    }
    check(cancel)?;
    if r.errors == 0 {
        out.flush()?;
        check(cancel)?;
    }
    for (j, p) in positions.iter().enumerate() {
        if *p != u64::MAX {
            r.positions[j] = r.bytes;
        }
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{tree::Part, Source};

    #[test]
    fn over_two_gibibytes_in_and_four_out_without_large_buffers() {
        // Many references to the same small block, no giant fixture on disk.
        let source = Source::from_bytes(vec![b'a'; 1 << 20], Enc::Utf8);
        let mut s = Snapshot::empty(Enc::Utf8);
        for _ in 0..2049 {
            s.append_part(Part::File(&source, 0, source.len())).unwrap();
        }
        struct Count(u64);
        impl Write for Count {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                assert!(b.len() <= 2 * BLOCK + 16);
                self.0 += b.len() as u64;
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count(0);
        let target = Target::Encoding { enc: Enc::Utf16Le, bom: true };
        let pos = [s.len() - 1, 1 << 31, s.len()];
        let r = convert(&s, target, pos, &mut count, &AtomicBool::new(false)).unwrap();
        assert_eq!(r.errors, 0);
        assert_eq!(r.positions, pos.map(|p| 2 * p + 2));
        assert_eq!(r.bytes, 2 * s.len() + 2);
        assert_eq!(count.0, r.bytes);
        assert!(r.bytes > u32::MAX as u64);
    }
}
