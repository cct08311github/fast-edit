//! Encodings. The document keeps the file's own bytes; text is decoded only for display.
use encoding_rs::{DecoderResult, EncoderResult};
use memchr::{memchr_iter, memrchr_iter};
use std::sync::OnceLock;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enc {
    Utf8,
    Utf16Le,
    Utf16Be,
    Big5,
    Gb18030,
    ShiftJis,
    EucKr,
    Windows1250,
    Windows1251,
    Windows1252,
    Windows1253,
    Windows1254,
    Windows1255,
    Windows1256,
    Windows1257,
    Windows1258,
    Iso8859_2,
    Iso8859_3,
    Iso8859_4,
    Iso8859_5,
    Iso8859_6,
    Iso8859_7,
    Iso8859_8,
    Iso8859_13,
    Iso8859_14,
    Iso8859_15,
    Koi8R,
    Koi8U,
    MacCyrillic,
    Oem866,
    Windows874,
}

// Keep command suffixes, display names and Windows code pages together.
// Aliases share a single codec, menu choice and on-disk identifier.
macro_rules! charsets {
    ($($variant:ident, $key:literal, $name:literal, $codec:ident, $($cp:literal)|+;)+) => {
        impl Enc {
            pub const fn key(self) -> &'static str {
                match self { $(Self::$variant => $key,)+ }
            }
            pub const fn name(self) -> &'static str {
                match self { $(Self::$variant => $name,)+ }
            }
            pub const fn from_code_page(cp: u32) -> Option<Self> {
                match cp { $($($cp)|+ => Some(Self::$variant),)+ _ => None }
            }
            pub(crate) fn rs(self) -> &'static encoding_rs::Encoding {
                match self { $(Self::$variant => encoding_rs::$codec,)+ }
            }
        }
    };
}

charsets! {
    Utf8, "utf8", "UTF-8", UTF_8, 65001;
    Utf16Le, "utf16le", "UTF-16 LE", UTF_16LE, 1200;
    Utf16Be, "utf16be", "UTF-16 BE", UTF_16BE, 1201;
    Big5, "big5", "Big5", BIG5, 950;
    Gb18030, "gb18030", "GB18030", GB18030, 936 | 54936;
    ShiftJis, "shift_jis", "Shift-JIS", SHIFT_JIS, 932;
    EucKr, "euc_kr", "EUC-KR（Windows-949）", EUC_KR, 949 | 51949;
    Windows1250, "windows1250", "Windows-1250", WINDOWS_1250, 1250;
    Windows1251, "windows1251", "Windows-1251", WINDOWS_1251, 1251;
    Windows1252, "windows1252", "Windows-1252（含 ISO 8859-1）", WINDOWS_1252, 1252 | 28591;
    Windows1253, "windows1253", "Windows-1253", WINDOWS_1253, 1253;
    Windows1254, "windows1254", "Windows-1254（含 ISO 8859-9）", WINDOWS_1254, 1254 | 28599;
    Windows1255, "windows1255", "Windows-1255", WINDOWS_1255, 1255;
    Windows1256, "windows1256", "Windows-1256", WINDOWS_1256, 1256;
    Windows1257, "windows1257", "Windows-1257", WINDOWS_1257, 1257;
    Windows1258, "windows1258", "Windows-1258", WINDOWS_1258, 1258;
    Iso8859_2, "iso8859_2", "ISO 8859-2", ISO_8859_2, 28592;
    Iso8859_3, "iso8859_3", "ISO 8859-3", ISO_8859_3, 28593;
    Iso8859_4, "iso8859_4", "ISO 8859-4", ISO_8859_4, 28594;
    Iso8859_5, "iso8859_5", "ISO 8859-5", ISO_8859_5, 28595;
    Iso8859_6, "iso8859_6", "ISO 8859-6", ISO_8859_6, 28596;
    Iso8859_7, "iso8859_7", "ISO 8859-7", ISO_8859_7, 28597;
    Iso8859_8, "iso8859_8", "ISO 8859-8", ISO_8859_8, 28598;
    Iso8859_13, "iso8859_13", "ISO 8859-13", ISO_8859_13, 28603;
    Iso8859_14, "iso8859_14", "ISO 8859-14", ISO_8859_14, 28604;
    Iso8859_15, "iso8859_15", "ISO 8859-15", ISO_8859_15, 28605;
    Koi8R, "koi8_r", "KOI8-R", KOI8_R, 20866;
    Koi8U, "koi8_u", "KOI8-U", KOI8_U, 21866;
    MacCyrillic, "mac_cyrillic", "Macintosh Cyrillic", X_MAC_CYRILLIC, 10007;
    Oem866, "oem866", "OEM 866", IBM866, 866;
    Windows874, "windows874", "Windows-874（TIS-620）", WINDOWS_874, 874;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Eol {
    CrLf,
    Lf,
    Cr,
}

impl Eol {
    pub(crate) fn bytes(self, enc: Enc) -> &'static [u8] {
        match (enc, self) {
            (Enc::Utf16Le, Self::CrLf) => b"\r\0\n\0",
            (Enc::Utf16Le, Self::Lf) => b"\n\0",
            (Enc::Utf16Le, Self::Cr) => b"\r\0",
            (Enc::Utf16Be, Self::CrLf) => b"\0\r\0\n",
            (Enc::Utf16Be, Self::Lf) => b"\0\n",
            (Enc::Utf16Be, Self::Cr) => b"\0\r",
            (_, Self::CrLf) => b"\r\n",
            (_, Self::Lf) => b"\n",
            (_, Self::Cr) => b"\r",
        }
    }

    pub(crate) fn at(enc: Enc, b: &[u8]) -> Option<Self> {
        if b.starts_with(Self::Cr.bytes(enc)) {
            Some(if b.starts_with(Self::CrLf.bytes(enc)) { Self::CrLf } else { Self::Cr })
        } else if b.starts_with(Self::Lf.bytes(enc)) {
            Some(Self::Lf)
        } else {
            None
        }
    }
}

/// Decoded text plus, for each UTF-16 unit and the end, its byte offset.
#[derive(Default, Clone)]
pub struct Decoded {
    pub text: Vec<u16>,
    pub offsets: Vec<u32>,
}
impl Decoded {
    /// UTF-16 position of a byte offset (rounded down to a character).
    pub fn unit_at(&self, byte: usize) -> usize {
        let mut unit = self.offsets.partition_point(|&o| o as usize <= byte).saturating_sub(1);
        // A surrogate pair or one Big5 code can span two UTF-16 units.
        while unit > 0 && self.offsets[unit - 1] == self.offsets[unit] {
            unit -= 1;
        }
        unit.min(self.text.len())
    }
}

impl Enc {
    /// Automatic detection candidates. Explicitly selected legacy encodings
    /// must not make an ambiguous file open with a different default.
    pub const ALL: [Enc; 5] = [Enc::Utf8, Enc::Big5, Enc::Gb18030, Enc::Utf16Le, Enc::Utf16Be];

    /// Additional manual choices in stable command order. Append only.
    pub const EXTRA: [Enc; 26] = [
        Self::ShiftJis,
        Self::EucKr,
        Self::Windows1250,
        Self::Windows1251,
        Self::Windows1252,
        Self::Windows1253,
        Self::Windows1254,
        Self::Windows1255,
        Self::Windows1256,
        Self::Windows1257,
        Self::Windows1258,
        Self::Iso8859_2,
        Self::Iso8859_3,
        Self::Iso8859_4,
        Self::Iso8859_5,
        Self::Iso8859_6,
        Self::Iso8859_7,
        Self::Iso8859_8,
        Self::Iso8859_13,
        Self::Iso8859_14,
        Self::Iso8859_15,
        Self::Koi8R,
        Self::Koi8U,
        Self::MacCyrillic,
        Self::Oem866,
        Self::Windows874,
    ];

    pub const fn is_legacy(self) -> bool {
        !matches!(self, Self::Utf8 | Self::Utf16Le | Self::Utf16Be)
    }
    /// Bytes per code unit. Every edit keeps offsets a multiple of this.
    pub fn unit(self) -> usize {
        if matches!(self, Enc::Utf16Le | Enc::Utf16Be) { 2 } else { 1 }
    }
    pub(crate) fn mbcs(self) -> bool {
        matches!(self, Enc::Big5 | Enc::Gb18030 | Enc::ShiftJis | Enc::EucKr)
    }
    pub fn bom(self, head: &[u8]) -> usize {
        match self {
            Enc::Utf8 if head.starts_with(&[0xEF, 0xBB, 0xBF]) => 3,
            Enc::Utf16Le if head.starts_with(&[0xFF, 0xFE]) => 2,
            Enc::Utf16Be if head.starts_with(&[0xFE, 0xFF]) => 2,
            _ => 0,
        }
    }

    fn unit16(self, c: u8) -> [u8; 2] {
        if self == Enc::Utf16Le {
            [c, 0]
        } else {
            [0, c]
        }
    }

    /// A selection or display row must not stop between CR and LF.
    pub(crate) fn splits_crlf(self, b: &[u8], at: usize) -> bool {
        let unit = self.unit();
        at >= unit && b.get(at - unit..at + unit) == Some(Eol::CrLf.bytes(self))
    }

    /// These three methods always treat LF as the newline, regardless of the source.
    pub fn count_newlines(self, b: &[u8]) -> u64 {
        self.count_breaks(b, false)
    }
    /// Offset just past the n-th LF (from 1).
    pub fn after_nth_newline(self, b: &[u8], n: u64) -> Option<usize> {
        self.after_nth_break(b, n, false)
    }
    /// Offset just past the last LF.
    pub fn after_last_newline(self, b: &[u8]) -> Option<usize> {
        self.after_last_break(b, false)
    }

    /// Only a CR-only source indexes CR instead of LF. Neither byte can be a
    /// trail byte in a supported legacy encoding or UTF-8.
    pub fn count_breaks(self, b: &[u8], cr_only: bool) -> u64 {
        let c = if cr_only { b'\r' } else { b'\n' };
        if self.unit() == 2 {
            let unit = self.unit16(c);
            b.chunks_exact(2).filter(|&u| u == unit).count() as u64
        } else {
            memchr_iter(c, b).count() as u64
        }
    }
    /// Offset just past the n-th indexed break (from 1).
    pub fn after_nth_break(self, b: &[u8], n: u64, cr_only: bool) -> Option<usize> {
        let k = usize::try_from(n).ok()?.checked_sub(1)?;
        let c = if cr_only { b'\r' } else { b'\n' };
        if self.unit() == 2 {
            let unit = self.unit16(c);
            // Skip the prefix with no candidate byte. A hit still needs an aligned unit check.
            let start = memchr::memchr(c, b)? & !1;
            b[start..].chunks_exact(2).enumerate().filter(|&(_, u)| u == unit).nth(k).map(|(i, _)| start + i * 2 + 2)
        } else {
            memchr_iter(c, b).nth(k).map(|i| i + 1)
        }
    }
    /// Offset just past the last indexed break.
    pub fn after_last_break(self, b: &[u8], cr_only: bool) -> Option<usize> {
        let c = if cr_only { b'\r' } else { b'\n' };
        if self.unit() == 2 {
            let unit = self.unit16(c);
            b.chunks_exact(2).enumerate().rev().find(|&(_, u)| u == unit).map(|(i, _)| i * 2 + 2)
        } else {
            memrchr_iter(c, b).next().map(|i| i + 1)
        }
    }

    /// Check inside a page, excluding a leading LF and a trailing CR that may pair across pages.
    /// Reduce over pairs without branching per character, so this loop can vectorize.
    pub(crate) fn has_unpaired_break(self, b: &[u8]) -> bool {
        fn unpaired<T: PartialEq>(units: &[T], cr: T, lf: T) -> bool {
            let mut found = false;
            for pair in units.windows(2) {
                found |= (pair[0] == cr) ^ (pair[1] == lf);
            }
            found
        }
        if self.unit() == 2 {
            unpaired(b.as_chunks::<2>().0, self.unit16(b'\r'), self.unit16(b'\n'))
        } else {
            unpaired(b, b'\r', b'\n')
        }
    }

    /// The decoder decides how much of an invalid pair to consume, but for a
    /// second byte in the trail range (see `unassigned`). A bad Shift-JIS or
    /// EUC-KR lead before other ASCII must not swallow the ASCII byte.
    fn extra_unit(self, b: &[u8]) -> (usize, Option<u16>) {
        let lead = match self {
            Self::ShiftJis => matches!(b[0], 0x81..=0x9F | 0xE0..=0xFC),
            Self::EucKr => matches!(b[0], 0x81..=0xFE),
            _ => false,
        };
        let n = if lead && b.len() >= 2 { 2 } else { 1 };
        let mut units = [0; 2];
        let mut decoder = self.rs().new_decoder_without_bom_handling();
        match decoder.decode_to_utf16_without_replacement(&b[..n], &mut units, true) {
            (DecoderResult::InputEmpty, read, 1) if read == n => (n, Some(units[0])),
            (DecoderResult::Malformed(len, _), ..) if n == 1 || !self.unassigned(b[1]) => (len as usize, None),
            (DecoderResult::Malformed(..), ..) => (n, None),
            _ => (1, None),
        }
    }

    /// Whether a lead and this ASCII byte are one two-byte code even when the
    /// codec has no character for it, as for a user's own characters. The
    /// decoder would leave the second byte to stand alone, where an edit could
    /// reach half of the code. GB18030 assigns every such pair.
    fn unassigned(self, trail: u8) -> bool {
        match self {
            Self::Big5 | Self::ShiftJis => matches!(trail, 0x40..=0x7E),
            Self::EucKr => trail.is_ascii_alphabetic(),
            _ => false,
        }
    }

    /// Every two-byte Big5 or GB18030 sequence as the decoder reads it, indexed
    /// by lead and trail. Valid: one or two UTF-16 units, else `[0, length]`.
    fn pairs(self) -> &'static [[u16; 2]] {
        static BIG5: OnceLock<Box<[[u16; 2]]>> = OnceLock::new();
        static GB18030: OnceLock<Box<[[u16; 2]]>> = OnceLock::new();
        let table = if self == Self::Big5 { &BIG5 } else { &GB18030 };
        table.get_or_init(|| {
            (0x8100..0xFF00u16)
                .map(|code| {
                    let mut units = [0; 2];
                    let mut decoder = self.rs().new_decoder_without_bom_handling();
                    match decoder.decode_to_utf16_without_replacement(&code.to_be_bytes(), &mut units, true) {
                        (DecoderResult::InputEmpty, ..) => units,
                        (DecoderResult::Malformed(len, _), ..) => [0, if self.unassigned(code as u8) { 2 } else { u16::from(len) }],
                        (DecoderResult::OutputFull, ..) => unreachable!("two bytes give at most two units"),
                    }
                })
                .collect()
        })
    }

    /// The Big5 or GB18030 character at the start of `b`, which is not ASCII:
    /// its length and, unless it is a four-byte one, its UTF-16 units.
    /// Zero units mark bytes that are not a character.
    fn dbcs(self, b: &[u8]) -> (usize, [u16; 2]) {
        const BAD: [u16; 2] = [0; 2];
        match b[0] {
            0x80 if self == Self::Gb18030 => (1, [0x20AC, 0]),
            0x80 | 0xFF => (1, BAD),
            _ if b.len() < 2 => (1, BAD),
            lead if self == Self::Gb18030 && b[1].is_ascii_digit() => {
                if b.len() < 4 || !(0x81..=0xFE).contains(&b[2]) || !b[3].is_ascii_digit() {
                    return (1, BAD);
                }
                // Only two ranges of the four-byte space are assigned.
                let pointer = u32::from(lead - 0x81) * 12600
                    + u32::from(b[1] - b'0') * 1260
                    + u32::from(b[2] - 0x81) * 10
                    + u32::from(b[3] - b'0');
                let assigned = pointer <= 39419 || (189_000..=1_237_575).contains(&pointer);
                // Any nonzero unit says it is valid; the decoder supplies the text.
                (4, [u16::from(assigned), 0])
            }
            lead => match self.pairs()[usize::from(lead - 0x81) << 8 | usize::from(b[1])] {
                [0, n] => (usize::from(n), BAD),
                units => (2, units),
            },
        }
    }

    /// Length of the character at the start of `b` and whether it is valid.
    /// An empty slice has no character and returns (0, false).
    pub fn char_len(self, b: &[u8]) -> (usize, bool) {
        let Some(&c) = b.first() else { return (0, false) };
        match self {
            Enc::Utf8 => {
                let n = match c {
                    0..=0x7F => return (1, true),
                    0xC2..=0xDF => 2,
                    0xE0..=0xEF => 3,
                    0xF0..=0xF4 => 4,
                    _ => return (1, false),
                };
                if b.len() >= n && std::str::from_utf8(&b[..n]).is_ok() { (n, true) } else { (1, false) }
            }
            Enc::Utf16Le | Enc::Utf16Be => {
                if b.len() < 2 {
                    return (1, false);
                }
                let u = self.u16_at(b, 0);
                if (0xD800..0xDC00).contains(&u) && b.len() >= 4 && (0xDC00..0xE000).contains(&self.u16_at(b, 2)) {
                    (4, true)
                } else {
                    (2, !(0xD800..0xE000).contains(&u))
                }
            }
            Enc::Big5 | Enc::Gb18030 => {
                if c < 0x80 {
                    return (1, true);
                }
                let (n, units) = self.dbcs(b);
                (n, units[0] != 0)
            }
            _ if c.is_ascii() => (1, true),
            _ => {
                let (n, unit) = self.extra_unit(b);
                (n, unit.is_some())
            }
        }
    }
    fn u16_at(self, b: &[u8], i: usize) -> u16 {
        let a = [b[i], b[i + 1]];
        if self == Enc::Utf16Le { u16::from_le_bytes(a) } else { u16::from_be_bytes(a) }
    }

    /// Moves `at` back to a character start, given the bytes before and after it.
    pub fn snap(self, b: &[u8], at: usize) -> usize {
        if at == 0 || at >= b.len() {
            return at.min(b.len());
        }
        match self {
            Enc::Utf8 => {
                for back in 0..=3.min(at) {
                    if b[at - back] & 0xC0 != 0x80 {
                        let s = at - back;
                        return if s + self.char_len(&b[s..]).0 > at { s } else { at };
                    }
                }
                at
            }
            Enc::Utf16Le | Enc::Utf16Be => {
                let at = at & !1;
                let low = at >= 2 && at + 1 < b.len() && (0xDC00..0xE000).contains(&self.u16_at(b, at));
                if low && (0xD800..0xDC00).contains(&self.u16_at(b, at - 2)) { at - 2 } else { at }
            }
            _ if self.mbcs() => {
                // Start on a known boundary. Counting single-byte characters
                // to guess an alternate alignment breaks half-width kana.
                let mut i = b[..at].iter().rposition(|&c| c < 0x30).map_or(0, |i| i + 1);
                while i < at {
                    let n = self.char_len(&b[i..]).0;
                    if i + n > at {
                        return i;
                    }
                    i += n;
                }
                at
            }
            _ => at,
        }
    }

    /// For a legacy multibyte slice whose first byte may be a trail, return
    /// the first boundary at or after `at` only if every alignment agrees.
    /// Include up to three bytes of lookahead after `at`.
    pub(crate) fn known_boundary(self, b: &[u8], at: usize) -> Option<usize> {
        let skips = self.boundary_skips(b, at);
        (skips == [skips[0]; 4]).then_some(at + skips[0] as usize)
    }

    /// If the first character starts at byte i of this block, element i
    /// gives the number of continuation bytes to skip at the next block.
    pub(crate) fn boundary_skips(self, b: &[u8], at: usize) -> [u8; 4] {
        debug_assert!(self.mbcs());
        if let Some(i) = b[..at].iter().rposition(|&c| c < 0x30) {
            return [(self.step_to(b, i + 1, at) - at) as u8; 4];
        }
        let skip = |from| {
            let next = if from >= at { from } else { self.step_to(b, from, at) };
            (next - at) as u8
        };
        let (a, b) = (skip(0), skip(1));
        if self == Self::Gb18030 { [a, b, skip(2), skip(3)] } else { [a, b, a, b] }
    }

    /// From the character start `from`, the first character start at or after `to`.
    pub(crate) fn step_to(self, b: &[u8], from: usize, to: usize) -> usize {
        // A byte below 0x30 always ends a character.
        let mut i = b[from..to].iter().rposition(|&c| c < 0x30).map_or(from, |k| from + k + 1);
        while i < to {
            i += self.char_len(&b[i..]).0;
        }
        i
    }

    /// Decode a bounded slice such as one display row. Offsets are
    /// relative to the slice, not the entire file.
    ///
    /// # Panics
    /// If the caller supplies more than u32::MAX bytes at once.
    pub fn decode(self, b: &[u8]) -> Decoded {
        let end = u32::try_from(b.len()).expect("decode input must fit in a u32");
        let mut d = Decoded { text: Vec::with_capacity(b.len()), offsets: Vec::with_capacity(b.len() + 1) };
        // Decode a valid UTF-8 row in one pass after validation. Invalid or
        // partial sequences still follow the byte-wise recovery rules below.
        if self == Self::Utf8 {
            if b.is_ascii() {
                d.text.extend(b.iter().map(|&c| u16::from(c)));
                d.offsets.extend(0..=end);
                return d;
            }
            if let Ok(row) = std::str::from_utf8(b) {
                for (at, c) in row.char_indices() {
                    for &unit in c.encode_utf16(&mut [0; 2]).iter() {
                        d.text.push(unit);
                        d.offsets.push(at as u32);
                    }
                }
                d.offsets.push(end);
                return d;
            }
        }
        let mut i = 0;
        let mut tmp = [0u16; 2];
        while i < b.len() {
            let at = i as u32;
            if !b[i].is_ascii() && self.is_legacy() {
                if matches!(self, Self::Big5 | Self::Gb18030) {
                    let (n, units) = self.dbcs(&b[i..]);
                    if units[0] == 0 {
                        d.text.push(0xFFFD);
                        d.offsets.push(at);
                    } else if n == 4 {
                        for u in self.rs().decode_without_bom_handling(&b[i..i + n]).0.encode_utf16() {
                            d.text.push(u);
                            d.offsets.push(at);
                        }
                    } else {
                        for &u in units.iter().take_while(|&&u| u != 0) {
                            d.text.push(u);
                            d.offsets.push(at);
                        }
                    }
                    i += n;
                } else {
                    let (n, unit) = self.extra_unit(&b[i..]);
                    d.text.push(unit.unwrap_or(0xFFFD));
                    d.offsets.push(at);
                    i += n;
                }
                continue;
            }
            let (n, ok) = self.char_len(&b[i..]);
            let ch = &b[i..i + n];
            i += n;
            let mut push = |u: u16| {
                d.text.push(u);
                d.offsets.push(at);
            };
            if !ok {
                push(0xFFFD);
            } else if n == 1 {
                push(ch[0] as u16);
            } else if self.unit() == 2 {
                (0..n / 2).for_each(|k| push(self.u16_at(ch, k * 2)));
            } else {
                let c = std::str::from_utf8(ch).unwrap().chars().next().unwrap();
                c.encode_utf16(&mut tmp).iter().for_each(|&u| push(u));
            }
        }
        d.offsets.push(end);
        d
    }

    /// `Err` carries the first character this encoding cannot represent
    /// exactly. An encoder can accept an alias that decodes as another
    /// character, for example a yen sign becoming a backslash in Shift-JIS.
    pub fn encode(self, s: &str) -> Result<Vec<u8>, char> {
        match self {
            Enc::Utf8 => Ok(s.as_bytes().to_vec()),
            Enc::Utf16Le => Ok(s.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Enc::Utf16Be => Ok(s.encode_utf16().flat_map(u16::to_be_bytes).collect()),
            _ if s.is_ascii() => Ok(s.as_bytes().to_vec()),
            _ => {
                let mut result = Vec::with_capacity(s.len());
                let mut encoder = self.rs().new_encoder();
                let mut remaining = s;
                let mut buf = [0; 4096];
                while !remaining.is_empty() {
                    let (status, read, n) = encoder.encode_from_utf8_without_replacement(remaining, &mut buf, true);
                    let (back, bad) = self.rs().decode_without_bom_handling(&buf[..n]);
                    let expected = &remaining[..read];
                    if bad || back != expected {
                        let mut got = back.chars();
                        if let Some(lost) = expected.chars().find(|&ch| got.next() != Some(ch)) {
                            return Err(lost);
                        }
                        return Err(remaining.chars().next().expect("nonempty input"));
                    }
                    if let EncoderResult::Unmappable(ch) = status {
                        return Err(ch);
                    }
                    result.extend_from_slice(&buf[..n]);
                    remaining = &remaining[read..];
                }
                Ok(result)
            }
        }
    }

    /// Whether a match at `at` starts on a character, not inside one.
    pub fn is_boundary(self, b: &[u8], at: usize) -> bool {
        at <= b.len() && self.snap(b, at) == at
    }
}

/// Sample a page already read by the caller. If the first non-ASCII
/// character straddles the limit, borrow just its remaining UTF-8 bytes.
pub fn detect_prefix(head: &[u8], limit: usize) -> Option<Enc> {
    let sample = &head[..limit.min(head.len())];
    if limit < head.len() && sample.last().is_some_and(|b| !b.is_ascii()) {
        if let Err(error) = std::str::from_utf8(sample) {
            let start = error.valid_up_to();
            if error.error_len().is_none() && sample[..start].is_ascii() {
                let (n, valid) = Enc::Utf8.char_len(&head[start..]);
                if valid {
                    return detect(&head[..start + n]);
                }
            }
        }
    }
    detect(sample)
}

/// Require substantial multibyte evidence and one isolated fault. An
/// inserted FF can also split a valid scalar into two invalid fragments.
fn one_bad_byte_in_utf8(b: &[u8]) -> bool {
    let mut valid = 0;
    let mut gap = Vec::with_capacity(5);
    for chunk in b.utf8_chunks() {
        if !chunk.invalid().is_empty() {
            if (!gap.is_empty() && !chunk.valid().is_empty()) || gap.len() + chunk.invalid().len() > 5 {
                return false;
            }
            gap.extend_from_slice(chunk.invalid());
        }
        valid += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
    }
    if valid < 16 {
        return false;
    }
    if gap.len() == 1 {
        return true;
    }
    let Some(bad) = gap.iter().position(|&byte| byte == 0xff) else { return false };
    gap.remove(bad);
    std::str::from_utf8(&gap).is_ok()
}

/// Guess from a sample. `None` means pure ASCII: any single-byte-compatible guess fits.
pub fn detect(b: &[u8]) -> Option<Enc> {
    for e in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        if e.bom(b) > 0 {
            return Some(e);
        }
    }
    let utf8 = std::str::from_utf8(b);
    let n = b.len().min(1 << 16) & !1;
    if n >= 4 {
        let zero = |odd: usize| b[..n].iter().skip(odd).step_by(2).filter(|&&c| c == 0).count();
        let (even, odd) = (zero(0), zero(1));
        let nl = |e: Enc| e.count_newlines(&b[..n]);
        // A single NUL beside LF is weak evidence in otherwise valid
        // UTF-8. An incomplete final character may just be a sample cut.
        let invalid_utf8 = utf8.is_err_and(|e| e.error_len().is_some());
        let dominant = |zeros: usize, other: usize| zeros >= 2 && zeros > n / 8 && other * 8 < zeros;
        if dominant(odd, even) || invalid_utf8 && nl(Enc::Utf16Le) > 0 && nl(Enc::Utf16Be) == 0 && odd > 0 {
            return Some(Enc::Utf16Le);
        }
        if dominant(even, odd) || invalid_utf8 && nl(Enc::Utf16Be) > 0 && nl(Enc::Utf16Le) == 0 && even > 0 {
            return Some(Enc::Utf16Be);
        }
    }
    if b.is_ascii() {
        return None;
    }
    match utf8 {
        Ok(_) => return Some(Enc::Utf8),
        // A sample may end inside a character.
        Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 && !b[..e.valid_up_to()].is_ascii() => {
            return Some(Enc::Utf8)
        }
        _ => {}
    }
    // Common characters sit in the first Big5 plane (A4-C6) and in GB2312 (B0-D7 with a high trail).
    let score = |e: Enc| {
        let (mut i, mut s, mut invalid) = (0, 0i64, false);
        while i < b.len() {
            let (n, ok) = e.char_len(&b[i..]);
            if !ok {
                // A sample can end partway through a four-byte GB18030
                // character. FF cannot belong to either legacy encoding.
                invalid |= b.len() - i >= 4 || b[i] == 0xff;
                s -= 20;
            } else if n > 1 {
                let bad = e.rs().decode_without_bom_handling(&b[i..i + n]).1;
                invalid |= bad;
                let common = match e {
                    Enc::Big5 => matches!(b[i], 0xA4..=0xC6),
                    _ => matches!(b[i], 0xB0..=0xD7) && b[i + 1] >= 0xA1,
                };
                s += if bad { -20 } else if common { 3 } else { 0 };
            }
            i += n;
        }
        (s, invalid)
    };
    let (big5, bad_big5) = score(Enc::Big5);
    let (gb, bad_gb) = score(Enc::Gb18030);
    // Keep a well-supported UTF-8 reading through a single corrupt byte
    // only when neither legacy decoder could consume a legal sample.
    if bad_big5 && bad_gb && one_bad_byte_in_utf8(b) {
        return Some(Enc::Utf8);
    }
    Some(if big5 >= gb { Enc::Big5 } else { Enc::Gb18030 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_utf8_character_can_cross_the_sample_limit() {
        let limit = 64 * 1024;
        for text in ["é", "中", "😀"] {
            for split in 1..text.len() {
                let mut page = vec![b'a'; limit - split];
                page.extend(text.as_bytes());
                page.push(0xff); // Outside the completed character.
                assert_eq!(crate::detect_prefix(&page, limit), Some(Enc::Utf8), "{text} {split}");
            }
        }
        let complete = b"abc\xe4\xb8";
        assert_eq!(detect(complete), Some(Enc::Big5));
        assert_eq!(crate::detect_prefix(complete, complete.len()), detect(complete));
        assert_eq!(crate::detect_prefix(complete, usize::MAX), detect(complete));
        assert_eq!(crate::detect_prefix(b"abc\xe4\xb8!", complete.len()), detect(complete));
        assert_eq!(crate::detect_prefix(b"abc\xe4\xb8\xad", 3), None);
        assert_eq!(crate::detect_prefix(complete, 0), None);
    }

    #[test]
    fn one_aligned_line_break_and_nul_are_not_utf16_evidence_in_utf8() {
        for data in [b"abcde\r\n\0".as_slice(), b"abcdef\0\n", b"ab\n\0", b"ab\0\n"] {
            assert_eq!(detect(data), None, "{data:?}");
        }
        for data in ["中文\n\0", "中文\0\n"] {
            assert_eq!(detect(data.as_bytes()), Some(Enc::Utf8));
            let mut cut = data.as_bytes().to_vec();
            cut.push(0xe4);
            assert_eq!(detect(&cut), Some(Enc::Utf8));
        }
    }

    #[test]
    fn short_utf16_and_chinese_lines_still_identify_their_byte_order() {
        for enc in [Enc::Utf16Le, Enc::Utf16Be] {
            for n in 2..=8 {
                for ending in ["", "\n", "\r\n"] {
                    let text = "a".repeat(n) + ending;
                    assert_eq!(detect(&enc.encode(&text).unwrap()), Some(enc), "{enc:?} {text:?}");
                }
            }
            let chinese = enc.encode("繁體中文文字測試資料\n第二行文字").unwrap();
            assert_eq!(detect(&chinese), Some(enc));
        }
    }

    #[test]
    fn byte_offsets_round_down_to_the_first_unit_of_a_character() {
        for (enc, bytes, units) in [
            (Enc::Utf8, "中".as_bytes().to_vec(), 1),
            (Enc::Utf8, "😀".as_bytes().to_vec(), 2),
            (Enc::Utf16Le, Enc::Utf16Le.encode("😀").unwrap(), 2),
            (Enc::Utf16Be, Enc::Utf16Be.encode("😀").unwrap(), 2),
            (Enc::Big5, vec![0x88, 0x62], 2),
            (Enc::Gb18030, Enc::Gb18030.encode("😀").unwrap(), 2),
            (Enc::ShiftJis, Enc::ShiftJis.encode("あ").unwrap(), 1),
            (Enc::EucKr, Enc::EucKr.encode("가").unwrap(), 1),
        ] {
            let a = enc.encode("a").unwrap();
            let row = enc.decode(&[&a[..], &bytes, &a].concat());
            let end = a.len() + bytes.len();
            assert_eq!(row.text.len(), units + 2);
            for byte in a.len()..end {
                assert_eq!(row.unit_at(byte), 1, "{enc:?} {byte}");
            }
            assert_eq!(row.unit_at(end), units + 1);
            assert_eq!(row.unit_at(end + a.len()), units + 2);
            assert_eq!(row.unit_at(usize::MAX), units + 2);
        }
        assert_eq!(Decoded::default().unit_at(1), 0);
        assert_eq!(Enc::Utf8.decode(b"\xff\0").unit_at(1), 1);
    }
}
