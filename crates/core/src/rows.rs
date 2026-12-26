//! Display rows: one per line, except that a very long line is cut into pieces.
//!
//! A cut sits at a multiple of `CUT` (adjusted to a character start) when no
//! newline lies in the `CUT` bytes before it. The rule only looks at nearby
//! bytes, so any position in a 500 MB line finds its row without scanning the line.
use crate::source::Access;
use crate::tree::Snapshot;

pub const CUT: u64 = 2048;

impl Snapshot {
    fn cut(&self, b: &[u8], base: u64, i: usize, access: Access) -> Option<u64> {
        let at = base + i as u64;
        let start = i - CUT as usize;
        let enc = self.enc;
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
            if !e.splits_crlf(&b, i) && e.count_breaks(&b[i - CUT as usize..i], self.cr_only()) == 0 {
                let cut = self.cut(&b, base, i, access)?;
                if cut <= p && cut < self.len() {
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
            if k >= CUT && !e.splits_crlf(&b, i) && e.count_breaks(&b[i - CUT as usize..i], self.cr_only()) == 0 {
                let cut = self.cut(&b, base, i, access)?;
                if cut > row && cut < self.len() {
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
