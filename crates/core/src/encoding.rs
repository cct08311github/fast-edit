//! Encodings. The document keeps the file's own bytes; text is decoded only for display.
use memchr::{memchr_iter, memrchr_iter};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Enc {
    Utf8,
    Utf16Le,
    Utf16Be,
    Big5,
    Gb18030,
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
        self.offsets.partition_point(|&o| (o as usize) < byte).min(self.text.len())
    }
}

impl Enc {
    pub const ALL: [Enc; 5] = [Enc::Utf8, Enc::Big5, Enc::Gb18030, Enc::Utf16Le, Enc::Utf16Be];

    pub fn name(self) -> &'static str {
        match self {
            Enc::Utf8 => "UTF-8",
            Enc::Utf16Le => "UTF-16 LE",
            Enc::Utf16Be => "UTF-16 BE",
            Enc::Big5 => "Big5",
            Enc::Gb18030 => "GB18030",
        }
    }
    /// Bytes per code unit. Every edit keeps offsets a multiple of this.
    pub fn unit(self) -> usize {
        if matches!(self, Enc::Utf16Le | Enc::Utf16Be) { 2 } else { 1 }
    }
    pub(crate) fn mbcs(self) -> bool {
        matches!(self, Enc::Big5 | Enc::Gb18030)
    }
    fn rs(self) -> &'static encoding_rs::Encoding {
        match self {
            Enc::Big5 => encoding_rs::BIG5,
            Enc::Gb18030 => encoding_rs::GB18030,
            _ => encoding_rs::UTF_8,
        }
    }
    pub fn bom(self, head: &[u8]) -> usize {
        match self {
            Enc::Utf8 if head.starts_with(&[0xEF, 0xBB, 0xBF]) => 3,
            Enc::Utf16Le if head.starts_with(&[0xFF, 0xFE]) => 2,
            Enc::Utf16Be if head.starts_with(&[0xFE, 0xFF]) => 2,
            _ => 0,
        }
    }

    fn is_nl16(self, u: &[u8]) -> bool {
        u == if self == Enc::Utf16Le { [0x0A, 0] } else { [0, 0x0A] }
    }
    // 0x0A is never a trail byte in Big5, GB18030 or UTF-8, so a byte scan is exact.
    pub fn count_newlines(self, b: &[u8]) -> u64 {
        if self.unit() == 2 {
            b.chunks_exact(2).filter(|u| self.is_nl16(u)).count() as u64
        } else {
            memchr_iter(b'\n', b).count() as u64
        }
    }
    /// Offset just past the n-th newline (from 1).
    pub fn after_nth_newline(self, b: &[u8], n: u64) -> Option<usize> {
        let k = (n as usize).checked_sub(1)?;
        if self.unit() == 2 {
            b.chunks_exact(2).enumerate().filter(|(_, u)| self.is_nl16(u)).nth(k).map(|(i, _)| i * 2 + 2)
        } else {
            memchr_iter(b'\n', b).nth(k).map(|i| i + 1)
        }
    }
    /// Offset just past the last newline.
    pub fn after_last_newline(self, b: &[u8]) -> Option<usize> {
        if self.unit() == 2 {
            b.chunks_exact(2).enumerate().rev().find(|(_, u)| self.is_nl16(u)).map(|(i, _)| i * 2 + 2)
        } else {
            memrchr_iter(b'\n', b).next().map(|i| i + 1)
        }
    }

    /// Length of the character at the start of `b` and whether it is valid.
    pub fn char_len(self, b: &[u8]) -> (usize, bool) {
        let c = b[0];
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
                if c == 0x80 || c == 0xFF || b.len() < 2 {
                    return (1, false);
                }
                let t = b[1];
                if self == Enc::Gb18030 && t.is_ascii_digit() {
                    let four = b.len() >= 4 && (0x81..=0xFE).contains(&b[2]) && b[3].is_ascii_digit();
                    return if four { (4, true) } else { (1, false) };
                }
                let ok = match self {
                    Enc::Big5 => matches!(t, 0x40..=0x7E | 0xA1..=0xFE),
                    _ => matches!(t, 0x40..=0x7E | 0x80..=0xFE),
                };
                if ok { (2, true) } else { (1, false) }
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
            Enc::Big5 | Enc::Gb18030 => {
                // A byte below 0x30 is never part of a multi-byte character: walk from there.
                // Without one, try both alignments and keep the one that reads better.
                let mut i = match b[..at].iter().rposition(|&c| c < 0x30) {
                    Some(i) => i + 1,
                    None => {
                        let oddness = |mut i: usize| {
                            let mut n = 0;
                            while i < at {
                                let (len, _) = self.char_len(&b[i..]);
                                n += (len == 1) as usize;
                                i += len;
                            }
                            n
                        };
                        (oddness(1) + 1 < oddness(0)) as usize
                    }
                };
                while i < at {
                    let n = self.char_len(&b[i..]).0;
                    if i + n > at {
                        return i;
                    }
                    i += n;
                }
                at
            }
        }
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

    pub fn decode(self, b: &[u8]) -> Decoded {
        let mut d = Decoded { text: Vec::with_capacity(b.len()), offsets: Vec::with_capacity(b.len() + 1) };
        let mut i = 0;
        let mut tmp = [0u16; 2];
        while i < b.len() {
            let at = i as u32;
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
            } else if self == Enc::Utf8 {
                let c = std::str::from_utf8(ch).unwrap().chars().next().unwrap();
                c.encode_utf16(&mut tmp).iter().for_each(|&u| push(u));
            } else {
                let (s, bad) = self.rs().decode_without_bom_handling(ch);
                if bad { push(0xFFFD) } else { s.encode_utf16().for_each(push) }
            }
        }
        d.offsets.push(b.len() as u32);
        d
    }

    /// `Err` carries the first character this encoding cannot represent.
    pub fn encode(self, s: &str) -> Result<Vec<u8>, char> {
        match self {
            Enc::Utf8 => Ok(s.as_bytes().to_vec()),
            Enc::Utf16Le => Ok(s.encode_utf16().flat_map(u16::to_le_bytes).collect()),
            Enc::Utf16Be => Ok(s.encode_utf16().flat_map(u16::to_be_bytes).collect()),
            _ => {
                let (b, _, bad) = self.rs().encode(s);
                if !bad {
                    return Ok(b.into_owned());
                }
                let mut t = [0; 4];
                Err(s.chars().find(|c| self.rs().encode(c.encode_utf8(&mut t)).2).unwrap_or('?'))
            }
        }
    }

    /// Whether a match at `at` starts on a character, not inside one.
    pub fn is_boundary(self, b: &[u8], at: usize) -> bool {
        match self {
            Enc::Utf8 => true,
            _ if self.mbcs() => self.snap(b, at) == at,
            _ => at % 2 == 0,
        }
    }
}

/// Guess from a sample. `None` means pure ASCII: any single-byte-compatible guess fits.
pub fn detect(b: &[u8]) -> Option<Enc> {
    for e in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        if e.bom(b) > 0 {
            return Some(e);
        }
    }
    let n = b.len().min(1 << 16) & !1;
    if n >= 4 {
        let zero = |odd: usize| b[..n].iter().skip(odd).step_by(2).filter(|&&c| c == 0).count();
        let (even, odd) = (zero(0), zero(1));
        let nl = |e: Enc| e.count_newlines(&b[..n]);
        if odd > n / 8 && even < odd / 8 || nl(Enc::Utf16Le) > 0 && nl(Enc::Utf16Be) == 0 && odd > 0 {
            return Some(Enc::Utf16Le);
        }
        if even > n / 8 && odd < even / 8 || nl(Enc::Utf16Be) > 0 && nl(Enc::Utf16Le) == 0 && even > 0 {
            return Some(Enc::Utf16Be);
        }
    }
    if b.is_ascii() {
        return None;
    }
    match std::str::from_utf8(b) {
        Ok(_) => return Some(Enc::Utf8),
        // A sample may end inside a character.
        Err(e) if e.error_len().is_none() && e.valid_up_to() > 0 && !b[..e.valid_up_to()].is_ascii() => {
            return Some(Enc::Utf8)
        }
        _ => {}
    }
    // Common characters sit in the first Big5 plane (A4-C6) and in GB2312 (B0-D7 with a high trail).
    let score = |e: Enc| {
        let (mut i, mut s) = (0, 0i64);
        while i < b.len() {
            let (n, ok) = e.char_len(&b[i..]);
            if !ok {
                s -= 20;
            } else if n > 1 {
                let bad = e.rs().decode_without_bom_handling(&b[i..i + n]).1;
                let common = match e {
                    Enc::Big5 => matches!(b[i], 0xA4..=0xC6),
                    _ => matches!(b[i], 0xB0..=0xD7) && b[i + 1] >= 0xA1,
                };
                s += if bad { -20 } else if common { 3 } else { 0 };
            }
            i += n;
        }
        s
    };
    let (big5, gb) = (score(Enc::Big5), score(Enc::Gb18030));
    Some(if big5 >= gb { Enc::Big5 } else { Enc::Gb18030 })
}
