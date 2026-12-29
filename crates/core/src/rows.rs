//! Display rows: one per line, except that a very long line is cut into pieces.
//!
//! A cut sits at or near a multiple of `CUT` when no newline lies in the
//! `CUT` bytes before that multiple. The rule only looks at nearby
//! bytes, so any position in a 500 MB line finds its row without scanning the line.
//! An ambiguous multibyte cut can return `None` until the character index is ready.
//! Retry after indexing, just as for a missing page after its read completes.
use crate::encoding::Eol;
use crate::source::Access;
use crate::tree::Snapshot;
use crate::Enc;
use std::cmp::Ordering;

pub const CUT: u64 = 2048;

/// A unique word start usually moves with the text after a nearby edit,
/// leaving the bytes of subsequent rows unchanged. Compare from the end
/// so an increasing numeric prefix does not always pick the first word.
fn word_start(bytes: &[u8]) -> Option<usize> {
    let mut words = bytes.windows(32).enumerate().filter(|(_, w)| {
        matches!(w[0], b' ' | b',' | b';' | b'|' | b'\t') && w[1].is_ascii_graphic()
    });
    let mut best = words.next()?;
    let mut unique = true;
    for word in words {
        match word.1.iter().rev().cmp(best.1.iter().rev()) {
            Ordering::Less => {
                best = word;
                unique = true;
            }
            Ordering::Equal => unique = false,
            Ordering::Greater => {}
        }
    }
    unique.then_some(best.0 + 1)
}

impl Snapshot {
    fn cut(&self, b: &[u8], base: u64, i: usize, access: Access) -> Option<u64> {
        let at = base + i as u64;
        let start = i - CUT as usize;
        let enc = self.enc;
        if enc == Enc::Utf8 {
            // Inside the already checked, break-free interval. Two ASCII
            // bytes guarantee a character boundary even in malformed UTF-8.
            const WINDOW: usize = CUT as usize / 4;
            if let Some(offset) = word_start(&b[i - WINDOW..i]) {
                return Some(base + (i - WINDOW + offset) as u64);
            }
        }
        if !enc.mbcs() {
            return Some(at - CUT + enc.snap(&b[start..], CUT as usize) as u64);
        }
        // Most runs have an unambiguous alignment. If all possible starts
        // do not converge, use the precise decoder state of the backing text.
        if let Some(next) = enc.known_boundary(&b[start..], CUT as usize) {
            return Some(at - CUT + next as u64);
        }
        let from = if base == 0 { 0 } else { self.character_anchor(at)? };
        let offset = (at - from) as usize;
        let next = if from >= base {
            enc.step_to(&b[(from - base) as usize..], 0, offset)
        } else {
            let bytes = self.read(from, (at + 3).min(self.len()), access)?;
            enc.step_to(&bytes, 0, offset)
        };
        Some(from + next as u64)
    }

    /// A physical line ending belongs to the preceding row, even when
    /// adjusting a cut to a character boundary lands exactly on the break.
    fn row_cut(&self, b: &[u8], base: u64, i: usize, access: Access) -> Option<Option<u64>> {
        let e = self.enc;
        let cr = self.cr_only();
        if e.splits_crlf(b, i) || e.count_breaks(&b[i - CUT as usize..i], cr) != 0 {
            return Some(None);
        }
        let cut = self.cut(b, base, i, access)?;
        let tail = &b[(cut - base) as usize..];
        let ending = if cr { Eol::Cr } else { Eol::Lf };
        let at_break = tail.starts_with(ending.bytes(e)) || (!cr && tail.starts_with(Eol::CrLf.bytes(e)));
        Some((!at_break && cut < self.len()).then_some(cut))
    }

    /// Start of the row containing `p`. Positions past the end, left over from before an
    /// edit, count as the end.
    pub fn row_start(&self, p: u64, access: Access) -> Option<u64> {
        let p = p.min(self.len());
        let e = self.enc;
        let base = p.saturating_sub(3 * CUT) / 2 * 2;
        let b = self.read(base, (p + CUT + 8).min(self.len()), access)?;
        let mut best = e.after_last_break(&b[..(p - base) as usize], self.cr_only()).map(|i| base + i as u64);
        if best.is_none() && base == 0 {
            best = Some(0);
        }
        let k = p / CUT * CUT;
        // At the very end of the file `k` itself is no cut, so the one before it counts too.
        for k in [k.saturating_sub(CUT), k, k + CUT] {
            if k == 0 || k >= self.len() || k < base + CUT {
                continue;
            }
            let i = (k - base) as usize;
            if let Some(cut) = self.row_cut(&b, base, i, access)? {
                if cut <= p {
                    best = Some(best.map_or(cut, |x| x.max(cut)));
                }
            }
        }
        best
    }

    /// Start of the row after the one starting at `row`. `Some(None)` at the end.
    pub fn next_row(&self, row: u64, access: Access) -> Option<Option<u64>> {
        if row >= self.len() {
            return Some(None);
        }
        let e = self.enc;
        // The same left margin as row_start, so both compute the same cuts.
        let first = (row / CUT + 1) * CUT;
        let base = first.saturating_sub(3 * CUT);
        let b = self.read(base, (first + CUT + 8).min(self.len()), access)?;
        let from = (row - base) as usize;
        let nl = e.after_nth_break(&b[from..], 1, self.cr_only()).map(|i| row + i as u64);
        for k in [first, first + CUT] {
            if k >= self.len() || nl.is_some_and(|n| n <= k) {
                break;
            }
            let i = (k - base) as usize;
            if let Some(cut) = self.row_cut(&b, base, i, access)? {
                if cut > row {
                    return Some(Some(cut));
                }
            }
        }
        Some(nl)
    }

    pub fn prev_row(&self, row: u64, access: Access) -> Option<Option<u64>> {
        let row = row.min(self.len());
        if row == 0 {
            return Some(None);
        }
        self.row_start(row.saturating_sub(self.enc.unit() as u64), access).map(Some)
    }
}
