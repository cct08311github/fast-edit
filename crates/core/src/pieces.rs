//! Splits the shown text of a long row, so only the part on screen has to be laid out.
//!
//! A cut is only made where laying out the two sides apart gives the same picture:
//! between characters that never join with a neighbour, and on a tab stop while
//! tabs still follow.

/// Rows up to this many UTF-16 units stay whole.
pub const WHOLE: usize = 512;
/// A piece of a longer row ends at the first safe place from here on.
pub const TARGET: usize = 256;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Piece {
    pub start: usize,
    pub end: usize,
    /// Only printable ASCII and common Chinese: its width is the sum of its characters'.
    pub simple: bool,
}

const TAB: u16 = 9;

fn plain(c: u16) -> bool {
    matches!(c, 0x20..=0x7E | 0x4E00..=0x9FFF)
}
/// Never part of a cluster with a neighbour. Includes the marks shown for control characters.
fn safe(c: u16) -> bool {
    plain(c) || matches!(c, 0x2400..=0x2421 | 0x2424)
}
/// Text read from right to left is reordered across the whole row.
fn rtl(c: u16) -> bool {
    matches!(c, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0xD802 | 0xD803 | 0xD83A | 0xD83B)
}

/// The pieces in order. There is always at least one, and together they cover `t`.
pub fn split(t: &[u16]) -> Vec<Piece> {
    let mut out = vec![];
    let mut start = 0;
    let piece = |a: usize, b: usize| Piece { start: a, end: b, simple: t[a..b].iter().all(|&c| plain(c)) };
    if t.len() > WHOLE && !t.iter().any(|&c| rtl(c)) {
        let last_tab = t.iter().rposition(|&c| c == TAB);
        let mut i = TARGET;
        while i < t.len() {
            // Tab stops count from the start of a piece, so that has to be on one.
            let before = t[i - 1] == TAB || safe(t[i - 1]) && last_tab.is_none_or(|k| k < i);
            if before && safe(t[i]) {
                out.push(piece(start, i));
                start = i;
                i += TARGET;
            } else {
                i += 1;
            }
        }
    }
    out.push(piece(start, t.len()));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }
    fn check(t: &[u16]) -> Vec<Piece> {
        let p = split(t);
        assert_eq!(p[0].start, 0);
        assert_eq!(p[p.len() - 1].end, t.len());
        if t.len() <= WHOLE || t.iter().any(|&c| rtl(c)) {
            assert_eq!(p.len(), 1);
        }
        for w in p.windows(2) {
            let i = w[0].end;
            assert_eq!(i, w[1].start);
            assert!(i - w[0].start >= TARGET);
            assert!(safe(t[i]) && (safe(t[i - 1]) || t[i - 1] == TAB), "cut at {i}");
            if t[i..].contains(&TAB) {
                assert_eq!(t[i - 1], TAB, "cut at {i} before a tab");
            }
        }
        for q in &p {
            assert_eq!(q.simple, t[q.start..q.end].iter().all(|&c| plain(c)));
        }
        p
    }

    #[test]
    fn short_rows_stay_whole() {
        assert_eq!(check(&[]).len(), 1);
        assert_eq!(check(&vec![b'a' as u16; 512]).len(), 1);
        let p = check(&vec![b'a' as u16; 513]);
        assert_eq!(p.iter().map(|q| (q.start, q.end)).collect::<Vec<_>>(), [(0, 256), (256, 512), (512, 513)]);
        assert!(p.iter().all(|q| q.simple));
    }

    #[test]
    fn tabs_keep_their_stops() {
        let t = units(&"abcdefg\t".repeat(200));
        let p = check(&t);
        assert!(p.len() > 3);
        assert!(p[1..].iter().all(|q| t[q.start - 1] == TAB));
        // One late tab: no cut before it, free cuts after it.
        let mut t = vec![b'a' as u16; 2000];
        t[900] = TAB;
        let p = check(&t);
        assert_eq!(p[0].end, 901);
        assert!(p.len() > 3);
        assert_eq!(check(&vec![TAB; 2000]).len(), 1);
    }

    #[test]
    fn right_to_left_stays_whole() {
        for s in ["א", "ع", "\u{FB1D}", "\u{FE80}", "\u{10800}", "\u{1E900}"] {
            let t = units(&format!("{}{s}", "a".repeat(1000)));
            assert_eq!(check(&t).len(), 1, "{s:?}");
        }
    }

    #[test]
    fn clusters_are_not_cut() {
        for s in ["😀", "e\u{301}", "葛\u{E0100}", "\u{2764}\u{FE0F}"] {
            for lead in 0..8 {
                let t = units(&format!("{}{}", "a".repeat(lead), s.repeat(600)));
                check(&t);
            }
        }
        // No safe place at all.
        assert_eq!(check(&units(&"é".repeat(2000))).len(), 1);
        let t = units(&format!("{}{}", "é".repeat(1000), "a".repeat(1000)));
        assert_eq!(check(&t)[0].end, 1001);
    }

    #[test]
    fn random_rows() {
        let parts = ["a", " ", "~", "中", "\t", "é", "\u{301}", "😀", "\u{2400}", "\u{2424}", "，", "\u{FE0F}", "א"];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n as u64) as usize
        };
        for round in 0..2000 {
            // Mostly without tabs or right-to-left text, so that most rows are really cut.
            let kinds = [4, 4, parts.len() - 1, parts.len()][round % 4];
            let len = next(3000);
            let mut s = String::new();
            for _ in 0..len {
                s.push_str(parts[next(kinds)]);
            }
            check(&units(&s));
        }
    }
}
