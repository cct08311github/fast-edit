//! Myers' O(ND) comparison in linear space, with limits, over symbol sequences.
//! Ranges wait on an explicit stack, so nothing recurses with the input.
use super::text::{Unit, BLANK, CLOSER};
use std::sync::atomic::{AtomicBool, Ordering};

/// Edit steps tried from each end before settling for the best point so far.
const COST: usize = 1024;

pub(super) struct Changed {
    /// Which elements of each side have no partner.
    pub a: Vec<bool>,
    pub b: Vec<bool>,
    pub coarse: bool,
}

struct Search<'a> {
    /// Furthest point reached on each diagonal, from the start and from the end.
    fwd: Vec<i32>,
    bwd: Vec<i32>,
    work: u64,
    /// Steps since cancellation was last looked at.
    unchecked: u64,
    coarse: bool,
    cancel: &'a AtomicBool,
}

/// `None` when cancelled.
pub(super) fn changed(a: &[u32], b: &[u32], work: u64, cancel: &AtomicBool) -> Option<Changed> {
    let mut out = Changed { a: vec![true; a.len()], b: vec![true; b.len()], coarse: false };
    let size = a.len() + b.len() + 3;
    let mut s = Search { fwd: vec![0; size], bwd: vec![0; size], work, unchecked: 0, coarse: false, cancel };
    let mut todo = vec![(0, a.len(), 0, b.len())];
    while let Some((mut al, mut ah, mut bl, mut bh)) = todo.pop() {
        while al < ah && bl < bh && a[al] == b[bl] {
            (out.a[al], out.b[bl]) = (false, false);
            (al, bl) = (al + 1, bl + 1);
        }
        while al < ah && bl < bh && a[ah - 1] == b[bh - 1] {
            (ah, bh) = (ah - 1, bh - 1);
            (out.a[ah], out.b[bh]) = (false, false);
        }
        if al == ah || bl == bh {
            continue;
        }
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        match s.split(&a[al..ah], &b[bl..bh]) {
            // Both halves must be smaller than the whole.
            Some((x, y)) if (x, y) != (0, 0) && (x, y) != (ah - al, bh - bl) => {
                todo.push((al + x, ah, bl + y, bh));
                todo.push((al, al + x, bl, bl + y));
            }
            _ => s.coarse = true,
        }
    }
    out.coarse = s.coarse;
    (!cancel.load(Ordering::Relaxed)).then_some(out)
}

impl Search<'_> {
    /// Counts `steps` against the budget. `false` to stop.
    fn spend(&mut self, steps: u64) -> bool {
        self.work = self.work.saturating_sub(steps);
        self.unchecked += steps;
        if self.unchecked >= 1 << 16 {
            self.unchecked = 0;
            if self.cancel.load(Ordering::Relaxed) {
                return false;
            }
        }
        self.work > 0
    }

    /// A point on a shortest path, or past the limit a good guess. `None` to give up.
    fn split(&mut self, a: &[u32], b: &[u32]) -> Option<(usize, usize)> {
        let (n, m) = (a.len() as isize, b.len() as isize);
        // Diagonal `d` holds the points with x - y = d.
        let at = |d: isize| (d + m + 1) as usize;
        let (low, high, mid) = (-m, n, n - m);
        let odd = mid & 1 != 0;
        let (mut fl, mut fh, mut bl, mut bh) = (0, 0, mid, mid);
        self.fwd[at(0)] = 0;
        self.bwd[at(mid)] = n as i32;
        for cost in 1.. {
            if fl > low {
                fl -= 1;
                self.fwd[at(fl - 1)] = -1;
            } else {
                fl += 1;
            }
            if fh < high {
                fh += 1;
                self.fwd[at(fh + 1)] = -1;
            } else {
                fh -= 1;
            }
            let mut d = fh;
            while d >= fl {
                let (left, right) = (self.fwd[at(d - 1)] as isize, self.fwd[at(d + 1)] as isize);
                let mut x = if left < right { right } else { left + 1 };
                let from = x;
                while x < n && x - d < m && a[x as usize] == b[(x - d) as usize] {
                    x += 1;
                }
                self.fwd[at(d)] = x as i32;
                if odd && bl <= d && d <= bh && self.bwd[at(d)] as isize <= x {
                    return Some((x as usize, (x - d) as usize));
                }
                if !self.spend((x - from) as u64 + 1) {
                    return None;
                }
                d -= 2;
            }
            if bl > low {
                bl -= 1;
                self.bwd[at(bl - 1)] = i32::MAX;
            } else {
                bl += 1;
            }
            if bh < high {
                bh += 1;
                self.bwd[at(bh + 1)] = i32::MAX;
            } else {
                bh -= 1;
            }
            let mut d = bh;
            while d >= bl {
                let (left, right) = (self.bwd[at(d - 1)] as isize, self.bwd[at(d + 1)] as isize);
                let mut x = if left < right { left } else { right - 1 };
                let from = x;
                while x > 0 && x - d > 0 && a[x as usize - 1] == b[(x - d) as usize - 1] {
                    x -= 1;
                }
                self.bwd[at(d)] = x as i32;
                if !odd && fl <= d && d <= fh && x <= self.fwd[at(d)] as isize {
                    return Some((x as usize, (x - d) as usize));
                }
                if !self.spend((from - x) as u64 + 1) {
                    return None;
                }
                d -= 2;
            }
            if cost >= COST {
                break;
            }
        }
        // Take whichever end got furthest.
        self.coarse = true;
        let ahead = (fl..=fh).rev().step_by(2).map(|d| {
            let x = (self.fwd[at(d)] as isize).min(n).min(m + d);
            (x, x - d)
        });
        let back = (bl..=bh).rev().step_by(2).map(|d| {
            let x = (self.bwd[at(d)] as isize).max(0).max(d);
            (x, x - d)
        });
        let (fx, fy) = ahead.max_by_key(|p| p.0 + p.1)?;
        let (bx, by) = back.min_by_key(|p| p.0 + p.1)?;
        let (x, y) = if fx + fy > n + m - bx - by { (fx, fy) } else { (bx, by) };
        (0 <= x && x <= n && 0 <= y && y <= m).then_some((x as usize, y as usize))
    }
}

/// How far the block `[s, e)` can move up, not passing `floor`, and still say the same.
pub(super) fn room_up(s: usize, e: usize, floor: usize, key: impl Fn(usize) -> u32) -> usize {
    (0..s - floor).take_while(|&n| key(s - n - 1) == key(e - n - 1)).count()
}
pub(super) fn room_down(s: usize, e: usize, ceil: usize, key: impl Fn(usize) -> u32) -> usize {
    (0..ceil - e).take_while(|&n| key(s + n) == key(e + n)).count()
}

/// Among equal answers, puts each block that is only deleted (or only inserted)
/// where it reads best: at blank lines and shallow indentation, not before a closer.
pub(super) fn slide(keys: &[u32], own: &mut [bool], other: &[bool], unit: impl Fn(usize) -> Unit) {
    let n = keys.len();
    // The price of a boundary before element `i`.
    let price = |i: usize| -> u32 {
        if i == 0 || i == n || unit(i - 1).has(BLANK) {
            return 0;
        }
        let u = unit(i);
        if u.has(BLANK) {
            1
        } else {
            2 + 2 * u.indent as u32 + u.has(CLOSER) as u32
        }
    };
    // `run` counts the partnered pairs since the last change on either side.
    let (mut i, mut j, mut run) = (0, 0, 0);
    while i < n {
        if j < other.len() && other[j] {
            (j, run) = (j + 1, 0);
        } else if !own[i] {
            (i, j, run) = (i + 1, j + 1, run + 1);
        } else {
            let s = i;
            while i < n && own[i] {
                i += 1;
            }
            let e = i;
            if j < other.len() && other[j] {
                run = 0;
                continue;
            }
            let after = (0..).take_while(|&k| e + k < n && j + k < other.len() && !own[e + k] && !other[j + k]).count();
            let up = room_up(s, e, s - run.min(s), |k| keys[k]);
            let down = room_down(s, e, e + after, |k| keys[k]);
            // Later wins a tie.
            let to = (s - up..=s + down).rev().min_by_key(|&t| price(t) + price(t + e - s)).unwrap_or(s);
            own[s..e].fill(false);
            own[to..to + e - s].fill(true);
            // The partners before the block are those before it in `other`.
            j = j + to - s;
            i = to + e - s;
            run = 0;
        }
    }
}
