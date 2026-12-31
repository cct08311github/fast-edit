//! Numbers that help to explain a measured stall: was the UI thread working, was it
//! held up, or did the whole machine stop. For reference only; no check uses them.
//! Times are microseconds since one fixed start.
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// The last N wake times of one witness thread. One writer, no locks, no allocation.
pub struct Wakes<const N: usize> {
    times: [AtomicU64; N],
    written: AtomicU64,
    stopped: AtomicBool,
}

impl<const N: usize> Wakes<N> {
    pub const fn new() -> Self {
        const { assert!(N > 0); }
        Self { times: [const { AtomicU64::new(0) }; N], written: AtomicU64::new(0), stopped: AtomicBool::new(false) }
    }

    /// Only the one writer may call this.
    pub fn record(&self, now: u64) {
        let n = self.written.load(Ordering::Relaxed);
        // A reader that sees this time also sees every count published before it.
        self.times[(n % N as u64) as usize].store(now, Ordering::Release);
        self.written.store(n + 1, Ordering::Release);
    }

    /// No more wakes will come, so the silence that follows says nothing.
    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    /// The longest time without a wake, counting only what lies within `from..now`.
    /// None if the record does not reach back to `from`.
    pub fn longest_gap(&self, from: u64, now: u64) -> Option<u64> {
        if now < from || self.stopped.load(Ordering::Acquire) {
            return None;
        }
        let (mut next, mut longest) = (now, 0);
        let written = self.written.load(Ordering::Acquire);
        for i in (written.saturating_sub(N as u64)..written).rev() {
            let t = self.times[(i % N as u64) as usize].load(Ordering::Acquire);
            // The writer may be filling the slot of `later - N`; that one and older are gone.
            let later = self.written.load(Ordering::Acquire);
            if i + N as u64 <= later {
                return None;
            }
            longest = longest.max(next.min(now).saturating_sub(t.max(from)));
            if t <= from {
                return Some(longest);
            }
            next = t;
        }
        None
    }
}

/// Whole-machine times as (idle, total), in any one unit.
pub type System = (u64, u64);

/// `own` is this process's processor time at both ends, in the unit of `system`.
pub fn detail(
    cycles: Option<(u64, u64)>,
    system: Option<(System, System)>,
    own: Option<(u64, u64)>,
    gap: Option<u64>,
) -> String {
    let cycles = match cycles.and_then(|(start, end)| end.checked_sub(start)) {
        Some(n) => format!("{:.1} 百萬週期", n as f64 / 1e6),
        None => "未知".to_string(),
    };
    let busy = system.and_then(|(start, end)| Some((end.0.checked_sub(start.0)?, end.1.checked_sub(start.1)?)));
    let busy = match busy {
        Some((_, 0)) => "區間太短".to_string(),
        Some((idle, total)) => {
            let share = |ticks: u64| ticks as f64 / total as f64 * 100.0;
            let own = match own.and_then(|(start, end)| end.checked_sub(start)) {
                // The two clocks are read at slightly different moments, so this can pass 100.
                Some(n) => format!("{:.0}%", share(n).min(100.0)),
                None => "未知".to_string(),
            };
            format!("{:.0}%（FastEdit 自己 {own}）", share(total.saturating_sub(idle)))
        }
        None => "未知".to_string(),
    };
    let gap = match gap {
        Some(us) => format!("{:.1} 毫秒", us as f64 / 1e3),
        None => "未知".to_string(),
    };
    format!("，畫面執行緒 {cycles}，全機忙碌 {busy}，見證執行緒最長未醒 {gap}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wakes(times: &[u64]) -> Wakes<8> {
        let w = Wakes::new();
        times.iter().for_each(|&t| w.record(t));
        w
    }

    #[test]
    fn the_longest_gap_includes_the_one_still_open() {
        let w = wakes(&[1000, 3000, 5000, 60_000, 62_000]);
        assert_eq!(w.longest_gap(4000, 63_000), Some(55_000));
        assert_eq!(w.longest_gap(60_000, 90_000), Some(28_000));
    }

    #[test]
    fn a_gap_counts_only_where_it_overlaps_the_stall() {
        // No wake during the whole stall.
        assert_eq!(wakes(&[1000]).longest_gap(2000, 52_000), Some(50_000));
        assert_eq!(wakes(&[1000, 80_000]).longest_gap(2000, 52_000), Some(50_000));
        // Silent from before the stall began.
        assert_eq!(wakes(&[1000, 41_000, 43_000]).longest_gap(31_000, 44_000), Some(10_000));
        // Wakes after `now`, made while reading.
        assert_eq!(wakes(&[1000, 3000, 9000, 11_000]).longest_gap(2000, 4000), Some(1000));
    }

    #[test]
    fn a_record_that_does_not_reach_back_is_unknown() {
        assert_eq!(wakes(&[]).longest_gap(0, 10), None);
        assert_eq!(wakes(&[500]).longest_gap(100, 900), None);
        let full = wakes(&[10, 20, 30, 40, 50, 60, 70, 80]);
        assert_eq!(full.longest_gap(25, 85), Some(10));
        // The oldest slot is the next to be written, so it is not trusted.
        assert_eq!(full.longest_gap(15, 85), None);
        full.record(90);
        full.record(100);
        assert_eq!(full.longest_gap(25, 105), None);
        assert_eq!(full.longest_gap(45, 105), Some(10));
        full.stop();
        assert_eq!(full.longest_gap(45, 105), None);
    }

    #[test]
    fn times_that_wrap_or_go_back_do_not_panic() {
        assert_eq!(wakes(&[10]).longest_gap(50, 40), None);
        assert_eq!(wakes(&[10, 90, 20]).longest_gap(30, 40), Some(10));
        assert_eq!(wakes(&[u64::MAX - 1, 2]).longest_gap(1, 5), None);
        assert_eq!(wakes(&[0, u64::MAX, 3]).longest_gap(1, 5), Some(4));
    }

    #[test]
    fn the_next_slot_cannot_be_read_before_its_count_is_published() {
        let w = Wakes::<1>::new();
        w.record(10);
        // Pause the writer between the two stores of record(20).
        w.times[0].store(20, Ordering::Release);
        assert_eq!(w.written.load(Ordering::Acquire), 1);
        assert_eq!(w.longest_gap(20, 30), None);
    }

    #[test]
    fn readers_never_treat_overwritten_slots_as_missed_wakes() {
        let w = Wakes::<16>::new();
        for n in 1..=10 {
            w.record(n);
        }
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..3 {
                scope.spawn(|| {
                    start.wait();
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
                    let mut checked = 0;
                    loop {
                        let end = w.written.load(Ordering::Acquire);
                        if let Some(gap) = w.longest_gap(end - 8, end) {
                            assert_eq!(gap, 1);
                            checked += 1;
                        }
                        if end == 10_000 {
                            break;
                        }
                        assert!(std::time::Instant::now() < deadline, "writer did not finish");
                        std::thread::yield_now();
                    }
                    assert!(checked > 0);
                });
            }
            start.wait();
            for n in 11..=10_000 {
                w.record(n);
            }
        });
        assert_eq!(w.longest_gap(9_990, 10_000), Some(1));
    }

    #[test]
    fn missing_numbers_are_unknown_and_not_zero() {
        let unknown = "，畫面執行緒 未知，全機忙碌 未知，見證執行緒最長未醒 未知";
        assert_eq!(detail(None, None, None, None), unknown);
        assert_eq!(detail(Some((5, 4)), Some(((5, 5), (4, 9))), Some((1, 2)), None), unknown);
        assert_eq!(detail(None, Some(((1, 9), (2, 8))), Some((1, 2)), None), unknown);
        assert_eq!(
            detail(Some((1_000_000, 13_300_000)), Some(((100, 200), (130, 240))), Some((7, 17)), Some(51_240)),
            "，畫面執行緒 12.3 百萬週期，全機忙碌 25%（FastEdit 自己 25%），見證執行緒最長未醒 51.2 毫秒"
        );
    }

    #[test]
    fn own_time_is_a_share_of_the_whole_machine_total() {
        // 100 ticks in all, none of them idle.
        let full = Some(((0, 0), (0, 100)));
        let busy = |system, own| detail(None, system, own, None);
        assert!(busy(full, Some((10, 48))).contains("全機忙碌 100%（FastEdit 自己 38%），"));
        assert!(busy(full, Some((0, 101))).contains("（FastEdit 自己 100%）"));
        assert!(busy(full, None).contains("全機忙碌 100%（FastEdit 自己 未知），"));
        assert!(busy(full, Some((48, 10))).contains("全機忙碌 100%（FastEdit 自己 未知），"));
        // Without a whole-machine total there is nothing to take a share of.
        assert!(busy(Some(((5, 9), (5, 9))), Some((1, 2))).contains("全機忙碌 區間太短，"));
        assert!(busy(None, Some((1, 2))).contains("全機忙碌 未知，"));
    }
}
