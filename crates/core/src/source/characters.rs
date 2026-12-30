//! Exact starts for multibyte encodings where even a long suffix can have two valid alignments.
//! Workers describe each block independently. Only the short joins need file order.
use super::{Enc, OnceLock, PAGE};

const STEP: usize = 16 * 1024;
const _: () = assert!(PAGE.is_multiple_of(STEP));
const EDGE: usize = 3; // A GB18030 character may continue for three bytes.

pub(crate) struct CharacterMap {
    enc: Enc,
    len: u64,
    /// Bytes to back up from each block start. 128 KiB for a 2 GiB file.
    back: Vec<u8>,
}

#[derive(Default)]
struct Block {
    head: [u8; EDGE],
    tail: [u8; EDGE],
    /// For each possible incoming alignment, the skip at the start of the tail.
    skips: [u8; 4],
    /// A fully ambiguous run has no CR or LF. Avoid scanning a long line twice.
    no_breaks: bool,
}

impl Block {
    fn scan(enc: Enc, b: &[u8]) -> Self {
        let mut block = Self::default();
        let n = EDGE.min(b.len());
        block.head[..n].copy_from_slice(&b[..n]);
        if b.len() == STEP {
            // Keep enough lookahead in this block to resolve every character
            // starting before the tail, even at the end of a worker's buffer.
            block.tail.copy_from_slice(&b[STEP - EDGE..]);
            (block.skips, block.no_breaks) = transition(enc, b);
        }
        block
    }
}

/// Within a run of bytes that can each be both lead and trail, every
/// alignment advances by pairs. Search from the right in vectorizable groups.
fn last_other(bytes: &[u8], both: impl Fn(u8) -> bool) -> Option<usize> {
    let mut end = bytes.len();
    for chunk in bytes.rchunks(512) {
        let mut found = false;
        for &byte in chunk {
            found |= !both(byte);
        }
        if found {
            return bytes[..end].iter().rposition(|&c| !both(c));
        }
        end -= chunk.len();
    }
    None
}

/// A line consisting entirely of GB18030 four-byte characters has two
/// possible phases even when the lead/digit alternation is obvious.
fn four_byte_run(b: &[u8], at: usize) -> Option<[u8; 4]> {
    let digit_first = b[0].is_ascii_digit();
    let (pairs, tail) = b[digit_first as usize..].as_chunks::<2>();
    let mut bad_lead = tail.first().is_some_and(|c| !(0x81..=0xfe).contains(c));
    let mut bad_digit = false;
    for &[lead, digit] in pairs {
        bad_lead |= !(0x81..=0xfe).contains(&lead);
        bad_digit |= !digit.is_ascii_digit();
    }
    if bad_lead || bad_digit {
        return None;
    }
    Some(std::array::from_fn(|i| {
        let first_lead = i + usize::from((i % 2 == 0) == digit_first);
        ((first_lead + 4 - at % 4) % 4) as u8
    }))
}

fn transition(enc: Enc, b: &[u8]) -> ([u8; 4], bool) {
    let at = b.len() - EDGE;
    if b[at - 1] < 0x30 {
        return ([0; 4], false);
    }
    let high = |c| (0x81..=0xfe).contains(&c);
    // Which bytes pair both as lead and as whatever follows a lead. The Big5 and
    // GB18030 decoders take two bytes for any lead before a non-ASCII byte.
    let last = match enc {
        Enc::Big5 | Enc::Gb18030 | Enc::EucKr => last_other(&b[..at], high),
        Enc::ShiftJis => last_other(&b[..at], |c| matches!(c, 0x81..=0x9f | 0xe0..=0xfc)),
        _ => unreachable!(),
    };

    // A final lead may borrow one or three bytes from the lookahead.
    let skip = (enc.char_len(&b[at - 1..]).0 - 1) as u8;
    let Some(i) = last else {
        let skips = std::array::from_fn(|start| if (at - start).is_multiple_of(2) { 0 } else { skip });
        return (skips, b[at..].iter().all(|&c| c >= 0x30));
    };
    if enc == Enc::Gb18030 && b[i].is_ascii_digit() && high(b[i + 1]) && b[i + 2].is_ascii_digit() {
        // A digit may be the second byte of a four-byte character.
        return match four_byte_run(b, at) {
            Some(skips) => (skips, true),
            None => (enc.boundary_skips(b, at), false),
        };
    }
    // Bytes outside the ambiguous set are not leads, so the next byte starts a
    // character.
    let start = i + 1;
    ([if (at - start).is_multiple_of(2) { 0 } else { skip }; 4], false)
}

impl CharacterMap {
    pub(crate) fn from_bytes(bytes: &[u8], enc: Enc) -> Option<Self> {
        if !enc.mbcs() || bytes.len() <= STEP {
            return None;
        }
        Self::join(enc, bytes.len() as u64, bytes.chunks(STEP).map(|b| Block::scan(enc, b)))
    }

    pub(super) fn is_for(&self, enc: Enc) -> bool {
        self.enc == enc
    }

    pub(crate) fn anchor(&self, enc: Enc, pos: u64) -> Option<u64> {
        if enc != self.enc || pos > self.len {
            return None;
        }
        if pos == self.len {
            return Some(pos);
        }
        let i = pos as usize / STEP;
        Some((i * STEP - self.back[i] as usize) as u64)
    }

    pub(crate) fn retained_bound(&self) -> u64 {
        size_of::<Self>() as u64 + self.back.capacity() as u64
    }

    fn join(enc: Enc, len: u64, blocks: impl Iterator<Item = Block>) -> Option<Self> {
        let mut back = Vec::new();
        back.try_reserve_exact(len.div_ceil(STEP as u64) as usize).ok()?;
        let mut edge = [0; 2 * EDGE];
        let mut incoming = 0;
        for (i, block) in blocks.enumerate() {
            let mut start = 0;
            if i != 0 {
                let n = EDGE.min(len as usize - i * STEP);
                edge[EDGE..EDGE + n].copy_from_slice(&block.head[..n]);
                // Incoming points to an exact boundary in the preceding tail.
                // Keep both the start at/before this cut and the first one at/after it.
                let mut at = incoming;
                while at < EDGE {
                    let next = at + enc.char_len(&edge[at..EDGE + n]).0;
                    if next > EDGE {
                        start = EDGE - at;
                    }
                    at = next;
                }
                incoming = at - EDGE;
            }
            back.push(start as u8);
            incoming = block.skips[incoming] as usize;
            edge[..EDGE].copy_from_slice(&block.tail);
        }
        Some(Self { enc, len, back })
    }
}

/// Parallel workers publish disjoint summaries. No input bytes need to be read again.
pub(super) struct Scan {
    enc: Enc,
    len: u64,
    blocks: Vec<OnceLock<Block>>,
}

impl Scan {
    pub(super) fn new(enc: Enc, len: u64) -> Option<Self> {
        debug_assert!(enc.mbcs());
        let blocks = super::index_slots(len.div_ceil(STEP as u64) as usize)?;
        Some(Self { enc, len, blocks })
    }

    /// Return true only when the alignment checks already ruled out every CR and LF.
    pub(super) fn record(&self, off: u64, bytes: &[u8]) -> bool {
        let mut no_breaks = true;
        for (cell, b) in self.blocks[off as usize / STEP..].iter().zip(bytes.chunks(STEP)) {
            let block = Block::scan(self.enc, b);
            no_breaks &= block.no_breaks;
            let _ = cell.set(block);
        }
        no_breaks
    }

    pub(super) fn finish(self) -> Option<CharacterMap> {
        CharacterMap::join(self.enc, self.len, self.blocks.into_iter().map(|c| c.into_inner().unwrap()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::Source;

    const LEGACY: [Enc; 4] = [Enc::Big5, Enc::Gb18030, Enc::ShiftJis, Enc::EucKr];

    fn check(enc: Enc, bytes: &[u8]) {
        let map = CharacterMap::from_bytes(bytes, enc).unwrap();
        let mut at = 0;
        let mut previous = 0;
        for cut in (0..bytes.len()).step_by(STEP) {
            while at < cut {
                previous = at;
                at += enc.char_len(&bytes[at..]).0;
            }
            let expected = if at == cut { cut } else { previous };
            for pos in [cut, (cut + STEP - 1).min(bytes.len() - 1)] {
                let anchor = map.anchor(enc, pos as u64).unwrap() as usize;
                assert_eq!(anchor, expected, "{enc:?} at {pos}");
                assert!(pos - anchor <= STEP + 3);
            }
        }
        let len = bytes.len() as u64;
        assert_eq!(map.anchor(enc, len), Some(len));
        assert_eq!(map.anchor(enc, len + 1), None);
        assert_eq!(map.anchor(Enc::Utf8, 0), None);
    }

    #[test]
    fn unaligned_big5_run_keeps_the_first_byte_of_each_pair() {
        let mut raw = vec![b'x'];
        raw.extend(vec![0xa4; 200_000]);
        check(Enc::Big5, &raw);
        let src = Source::from_bytes(raw, Enc::Big5);
        assert_eq!(src.character_anchor(Enc::Big5, 131_072), Some(131_071));
        assert_eq!(src.character_anchor(Enc::Gb18030, 131_072), None);
    }

    #[test]
    fn four_byte_characters_cover_every_phase_and_short_final_blocks() {
        for prefix in 0..4 {
            for extra in 0..4 {
                let mut bytes = vec![b'x'; prefix];
                bytes.extend([0x81, b'0', 0x81, b'1'].repeat(STEP));
                bytes.truncate(3 * STEP + extra);
                check(Enc::Gb18030, &bytes);
            }
        }
    }

    #[test]
    fn a_partial_lead_digit_run_needs_the_general_transition() {
        for distance in 1..=2 {
            let mut bytes = vec![0x81; STEP];
            let at = STEP - EDGE;
            let digit = at - distance;
            bytes[digit] = b'0';
            bytes[digit + 2] = b'1';
            assert!(four_byte_run(&bytes, at).is_none());
            assert_eq!(transition(Enc::Gb18030, &bytes), (Enc::Gb18030.boundary_skips(&bytes, at), false));
            bytes.extend_from_slice(&[0x81, b'2', 0x81]);
            check(Enc::Gb18030, &bytes);
        }
    }

    #[test]
    fn mixed_and_malformed_bytes_match_walking_from_the_start() {
        let mut state = 1u32;
        let mut bytes = vec![0; STEP * 48 + 1];
        let alphabet = [0x00, b'\n', b'0', b'9', b'X', 0x80, 0x81, 0x9f, 0xa0, 0xa4, 0xdf, 0xe0, 0xfc, 0xfe, 0xff];
        for byte in &mut bytes {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = alphabet[state as usize % alphabet.len()];
        }
        for enc in LEGACY {
            check(enc, &bytes);
        }
    }

    #[test]
    fn a_long_run_of_unmapped_big5_pairs_keeps_its_phase() {
        // 81..A0 lead but are not trail bytes of any character: still two at a time.
        for prefix in 0..2 {
            let mut bytes = vec![b'x'; prefix];
            bytes.resize(prefix + 4 * STEP, 0x90);
            bytes.push(b'\n');
            check(Enc::Big5, &bytes);
        }
    }

    #[test]
    fn ordinary_encodings_and_short_edits_do_not_build_a_map() {
        let bytes = vec![0x81; STEP + 1];
        for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Windows1252] {
            assert!(CharacterMap::from_bytes(&bytes, enc).is_none());
            assert_eq!(Source::from_bytes(bytes.clone(), enc).character_anchor(enc, 10), None);
        }
        assert!(CharacterMap::from_bytes(&bytes[..STEP], Enc::Big5).is_none());
        let src = Source::from_bytes(vec![0xa4; 10], Enc::Big5);
        assert_eq!(src.character_anchor(Enc::Big5, 9), Some(0));
        assert_eq!(Source::from_bytes(vec![], Enc::Big5).character_anchor(Enc::Big5, 0), Some(0));
    }

    #[test]
    fn a_long_ambiguous_run_must_not_hide_a_break_in_the_lookahead() {
        for enc in LEGACY {
            for i in 1..=EDGE {
                let mut bytes = vec![if enc == Enc::Big5 { 0xa4 } else { 0x81 }; PAGE];
                bytes[PAGE - i] = b'\n';
                let src = Source::from_bytes(bytes, enc);
                assert_eq!(src.index().unwrap().total, 1);
                assert_eq!(src.index().unwrap().first_crlf, Some(false));
            }
        }
    }

    #[test]
    fn each_ambiguous_pair_still_uses_two_bytes_under_the_decoder() {
        // Include unmapped pairs. A change in decoder error consumption
        // must not silently invalidate the fast path for long lines.
        for enc in LEGACY {
            for a in 0x81..=0xfe {
                for b in 0x81..=0xfe {
                    let both = |c| match enc {
                        Enc::ShiftJis => matches!(c, 0x81..=0x9f | 0xe0..=0xfc),
                        _ => true,
                    };
                    if both(a) && both(b) {
                        assert_eq!(enc.char_len(&[a, b]).0, 2, "{enc:?} {a:02x} {b:02x}");
                    }
                }
            }
        }
    }
}
