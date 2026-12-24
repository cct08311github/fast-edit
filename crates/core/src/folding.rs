//! Finding text while Traditional and Simplified, full and half width, and upper and lower case are the same.
//!
//! **Only for finding.** Never use it to decide that two names are the same file, that a name is taken or
//! that anything is safe. Replacing does not fold by default: whether it does is the caller's decision.
//!
//! The classes are data (`data/folding.txt`, format in its header): one UTF-16 unit folds to one unit,
//! surrogates never change and case is already in the table.
use crate::encoding::Enc;
use std::ops::Range;
use std::sync::OnceLock;

/// Two levels, so that the parts of Unicode without any class cost nothing.
struct Table {
    page: [u16; 256],
    /// What to XOR a unit with. The first page is all zeros.
    delta: Vec<[u16; 256]>,
}

fn table() -> &'static Table {
    static TABLE: OnceLock<Table> = OnceLock::new();
    TABLE.get_or_init(|| parse(include_bytes!("../data/folding.txt")))
}

fn parse(data: &[u8]) -> Table {
    let mut t = Table { page: [0; 256], delta: vec![[0; 256]] };
    for line in data.split(|&c| c == b'\n') {
        let (mut first, mut unit, mut digits) = (None, 0u16, 0);
        // The space added at the end closes the last number.
        for &c in line.iter().take_while(|&&c| c != b'#').chain(b" ") {
            if let Some(d) = (c as char).to_digit(16) {
                unit = unit << 4 | d as u16;
                digits += 1;
            } else if digits > 0 {
                let to = *first.get_or_insert(unit);
                if to != unit {
                    let high = (unit >> 8) as usize;
                    if t.page[high] == 0 {
                        t.page[high] = t.delta.len() as u16;
                        t.delta.push([0; 256]);
                    }
                    t.delta[t.page[high] as usize][(unit & 255) as usize] = unit ^ to;
                }
                (unit, digits) = (0, 0);
            }
        }
    }
    t.delta.shrink_to_fit();
    t
}

/// The unit that stands for the class of `unit`. The table is read on the first call.
pub fn fold(unit: u16) -> u16 {
    let t = table();
    unit ^ t.delta[t.page[(unit >> 8) as usize] as usize][(unit & 255) as usize]
}

/// Bytes the table takes once it is read.
pub fn table_bytes() -> usize {
    let t = table();
    std::mem::size_of::<Table>() + std::mem::size_of_val(&t.delta[..])
}

fn fold_char(c: char) -> char {
    u16::try_from(c as u32).ok().and_then(|u| char::from_u32(fold(u) as u32)).unwrap_or(c)
}

/// The bytes of one character in the document's encoding, and which part of the text it can stand for.
struct Variant {
    /// The bytes, first one highest, and zeros after them: compared as one number.
    key: u32,
    mask: u32,
    len: u8,
    class: u32,
}

/// The first four bytes of `b` as a key, with zeros for those it does not have.
#[inline]
fn head(b: &[u8]) -> u32 {
    match b.first_chunk() {
        Some(&four) => u32::from_be_bytes(four),
        None => {
            let mut four = [0; 4];
            four[..b.len()].copy_from_slice(b);
            u32::from_be_bytes(four)
        }
    }
}

/// A text to find, turned into the byte forms of every character of each class it needs.
pub(crate) struct Pattern {
    /// The class of each character of the text.
    text: Vec<u32>,
    /// For each prefix of `text`, the length of its longest border (Knuth-Morris-Pratt).
    border: Vec<usize>,
    /// Sorted by key. No character's bytes begin another's.
    variants: Vec<Variant>,
    /// The bytes a match can start with.
    lead: [bool; 256],
    /// One bit for each pair of bytes a match can start with.
    starts: Box<[u64; 1024]>,
    /// Bytes of the longest possible match.
    pub(crate) max_len: usize,
}

impl Pattern {
    /// `Err` carries a character for which the encoding has nothing of its class.
    pub(crate) fn new(text: &str, enc: Enc) -> Result<Pattern, char> {
        let mut wanted: Vec<char> = text.chars().map(fold_char).collect();
        wanted.sort_unstable();
        wanted.dedup();
        let class = |c: char| wanted.binary_search(&fold_char(c)).ok().map(|i| i as u32);
        let mut variants = Vec::new();
        let mut add = |b: &[u8], class: u32| {
            variants.push(Variant { key: head(b), mask: u32::MAX << (32 - 8 * b.len()), len: b.len() as u8, class });
        };
        // What a character of the document reads as, if it is exactly one.
        let read = |b: &[u8]| {
            let mut c = char::decode_utf16(enc.decode(b).text);
            match (c.next(), c.next()) {
                (Some(Ok(c)), None) if c != '\u{FFFD}' => Some(c),
                _ => None,
            }
        };
        let beyond = wanted.iter().copied().filter(|&c| c > '\u{FFFF}');
        for c in (0..=0xFFFF).filter_map(char::from_u32).chain(beyond) {
            let Some(class) = class(c) else { continue };
            let Ok(b) = enc.encode(c.encode_utf8(&mut [0; 4])) else { continue };
            if !enc.mbcs() || read(&b) == Some(c) {
                add(&b, class);
            }
        }
        if enc.mbcs() {
            // Some double-byte codes are only ever read, never written, so look at all of them.
            for code in 0x8140..=0xFEFEu16 {
                let b = code.to_be_bytes();
                if enc.char_len(&b) == (2, true) {
                    if let Some(class) = read(&b).and_then(class) {
                        add(&b, class);
                    }
                }
            }
        }
        variants.sort_unstable_by_key(|v| v.key);
        variants.dedup_by_key(|v| (v.key, v.len));

        let mut longest = vec![0; wanted.len()];
        for v in &variants {
            let l = &mut longest[v.class as usize];
            *l = (*l).max(v.len as usize);
        }
        let mut max_len = 0;
        let mut ids = Vec::new();
        for c in text.chars() {
            let id = class(c).expect("every character has its class");
            if longest[id as usize] == 0 {
                return Err(c);
            }
            max_len += longest[id as usize];
            ids.push(id);
        }
        let mut border = vec![0; ids.len()];
        let mut k = 0;
        for i in 1..ids.len() {
            while k > 0 && ids[i] != ids[k] {
                k = border[k - 1];
            }
            k += (ids[i] == ids[k]) as usize;
            border[i] = k;
        }
        let (mut lead, mut starts) = ([false; 256], Box::new([0u64; 1024]));
        for v in variants.iter().filter(|v| Some(&v.class) == ids.first()) {
            let pair = (v.key >> 16) as usize;
            lead[pair >> 8] = true;
            for p in pair..=pair | if v.len == 1 { 255 } else { 0 } {
                starts[p / 64] |= 1 << (p % 64);
            }
        }
        Ok(Pattern { text: ids, border, variants, lead, starts, max_len })
    }

    /// The class and length of the character at the start of `b`, if the text has its class.
    #[inline]
    fn class_at(&self, b: &[u8]) -> Option<(u32, usize)> {
        let head = head(b);
        let i = self.variants.partition_point(|v| v.key <= head);
        let v = &self.variants[i.checked_sub(1)?];
        (head & v.mask == v.key && v.len as usize <= b.len()).then_some((v.class, v.len as usize))
    }

    /// The next place in `[from, end)` whose first two bytes can start a match.
    #[inline]
    fn candidate(&self, b: &[u8], mut from: usize, end: usize) -> Option<usize> {
        let end = end.min(b.len());
        while from < end {
            from += b[from..end].iter().position(|&c| self.lead[c as usize])?;
            let p = (b[from] as usize) << 8 | b.get(from + 1).copied().unwrap_or(0) as usize;
            if self.starts[p / 64] & 1 << (p % 64) != 0 {
                return Some(from);
            }
            from += 1;
        }
        None
    }

    /// First match starting in `[at, last)`. `align(i)` is the first character start at or after `i`;
    /// it is called with rising positions.
    pub(crate) fn find(&self, b: &[u8], at: usize, last: usize, mut align: impl FnMut(usize) -> usize) -> Option<Range<usize>> {
        // `k` characters of the text are matched, from `from` up to `i`.
        let (mut i, mut from, mut k) = (at, at, 0);
        loop {
            if k == 0 {
                i = self.candidate(b, i, last)?;
                let start = align(i);
                if start != i {
                    i = start;
                    continue;
                }
                from = i;
            }
            let Some((class, len)) = self.class_at(&b[i..]) else {
                if k == 0 {
                    i += 1;
                }
                k = 0;
                continue;
            };
            while k > 0 && self.text[k] != class {
                let shorter = self.border[k - 1];
                for _ in shorter..k {
                    from += self.class_at(&b[from..]).expect("matched before").1;
                }
                k = shorter;
            }
            if k == 0 {
                from = i;
            }
            if from >= last {
                return None;
            }
            i += len;
            k += (self.text[k] == class) as usize;
            if k == self.text.len() {
                return Some(from..i);
            }
        }
    }
}
