//! One source for benchmark process counters. Failed samples cannot count as zero use.
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Threading::GetCurrentProcess;

// Process-wide temporary file sync counts. Correlation with a stall does
// not prove causation. Neither sampling nor updating takes a lock.
static STARTED: AtomicU64 = AtomicU64::new(0);
static ENDED: AtomicU64 = AtomicU64::new(0);
pub struct DiskSync(());
impl DiskSync {
    pub fn begin() -> Self {
        STARTED.fetch_add(1, Ordering::Relaxed);
        Self(())
    }
}
impl Drop for DiskSync {
    fn drop(&mut self) {
        ENDED.fetch_add(1, Ordering::Release);
    }
}

pub fn syncs() -> (u64, u64) {
    // Every observed completion publishes the corresponding start.
    let ended = ENDED.load(Ordering::Acquire);
    (STARTED.load(Ordering::Relaxed), ended)
}

pub fn copy_detail(bytes: Option<u64>, layout_ms: Option<f64>, (a, b): (u64, u64), (c, d): (u64, u64)) -> String {
    use std::fmt::Write;
    let mut note = String::new();
    if let Some(n) = bytes {
        let _ = write!(note, "，進度文字取樣 {n} 位元組");
    }
    if let Some(ms) = layout_ms {
        let _ = write!(note, "，取得介面排版物件最久 {ms:.1} 毫秒");
    }
    if bytes.is_some() || a != b || (a, b) != (c, d) {
        let _ = write!(note, "，暫存檔同步開始／結束累計 {a}/{b} → {c}/{d}");
    }
    note
}

/// Keep each attempt, including a lost target before a software retry.
/// Format only when the enclosing message sets a new maximum.
pub struct Submission {
    pub target: &'static str,
    pub released: Duration,
    pub trimmed: Duration,
    pub elapsed: Duration,
    pub error: Option<i32>,
}

thread_local! {
    static ATTEMPTS: std::cell::RefCell<Vec<Submission>> = const { std::cell::RefCell::new(Vec::new()) };
    static MATCHED: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

impl Submission {
    pub fn record(self) {
        ATTEMPTS.with(|v| v.borrow_mut().push(self));
    }
    pub fn clear() {
        ATTEMPTS.with(|v| v.borrow_mut().clear());
        MATCHED.set(None);
    }
    pub fn matched(shown: Instant) {
        if ATTEMPTS.with(|v| v.borrow().last().is_some_and(|s| s.error.is_none())) {
            MATCHED.set(Some(shown));
        }
    }
    #[cfg(feature = "bench")]
    pub fn last_draw() -> Option<Duration> {
        ATTEMPTS.with(|v| v.borrow().last().filter(|s| s.error.is_none()).map(|s| s.elapsed))
    }
    pub fn take_matched() -> Option<Instant> {
        MATCHED.take()
    }
    pub fn describe(note: &mut String) {
        ATTEMPTS.with(|v| {
            for attempt in v.borrow().iter() {
                attempt.append_to(note);
            }
        });
    }
    fn append_to(&self, note: &mut String) {
        use std::fmt::Write;
        let ms = |d: Duration| d.as_secs_f64() * 1e3;
        let _ = write!(note, "，{}目標釋放畫布 {:.1}、清理標籤 {:.1}、EndDraw {:.1} 毫秒",
            self.target, ms(self.released), ms(self.trimmed), ms(self.elapsed));
        if let Some(code) = self.error {
            let _ = write!(note, "（失敗 {code:#010X}）");
        } else {
            note.push_str("（成功）");
        }
    }
}

/// Sizes in MiB. Faults include soft faults on every thread of the process.
pub struct Usage {
    pub working: f64,
    pub private: f64,
    pub peak: f64,
    pub faults: u32,
}

pub fn usage(h: HANDLE) -> Result<Usage, String> {
    let mut m = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: m is writable for the entire call and size describes its actual layout.
    let ok = unsafe { K32GetProcessMemoryInfo(h, (&raw mut m).cast(), size) };
    sample(ok.as_bool(), m)
}

fn sample(ok: bool, m: PROCESS_MEMORY_COUNTERS_EX) -> Result<Usage, String> {
    if !ok || m.WorkingSetSize == 0 || m.PrivateUsage == 0 {
        return Err("無法取得記憶體用量".into());
    }
    let mb = |n: usize| n as f64 / 1048576.0;
    Ok(Usage {
        working: mb(m.WorkingSetSize),
        private: mb(m.PrivateUsage),
        peak: mb(m.PeakWorkingSetSize),
        faults: m.PageFaultCount,
    })
}

pub fn own_usage() -> Result<Usage, String> {
    // SAFETY: a pseudo handle to this process that must not be closed.
    usage(unsafe { GetCurrentProcess() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_software_retry_keeps_the_first_submission_and_its_error() {
        let mut note = String::new();
        let failed = Submission {
            target: "顯示卡",
            released: Duration::from_micros(200),
            trimmed: Duration::from_millis(1),
            elapsed: Duration::from_micros(65_500),
            error: Some(-1),
        };
        Submission::clear();
        let retry = Submission { target: "軟體", elapsed: Duration::ZERO, error: None, ..failed };
        failed.record();
        let shown = Instant::now();
        Submission::matched(shown);
        assert!(Submission::take_matched().is_none());
        retry.record();
        assert!(Submission::take_matched().is_none());
        Submission::matched(shown);
        assert_eq!(Submission::take_matched(), Some(shown));
        assert!(Submission::take_matched().is_none());
        Submission::describe(&mut note);
        assert_eq!(note, concat!(
            "，顯示卡目標釋放畫布 0.2、清理標籤 1.0、EndDraw 65.5 毫秒（失敗 0xFFFFFFFF）",
            "，軟體目標釋放畫布 0.2、清理標籤 1.0、EndDraw 0.0 毫秒（成功）"
        ));
        Submission::matched(shown);
        Submission::clear();
        assert!(Submission::take_matched().is_none());
        note.clear();
        Submission::describe(&mut note);
        assert!(note.is_empty());
        Submission::matched(shown);
        assert!(Submission::take_matched().is_none());
    }

    #[test]
    fn syncs_are_reported_even_without_a_progress_paint() {
        assert!(copy_detail(None, None, (1, 1), (1, 1)).is_empty());
        assert!(copy_detail(None, Some(0.0), (0, 0), (0, 0)).contains("最久 0.0 毫秒"));
        assert!(!copy_detail(Some(0), None, (0, 0), (0, 0)).contains("排版"));
        for after in [(1, 0), (1, 1)] {
            let note = copy_detail(None, None, (1, 0), after);
            assert!(note.contains("暫存檔同步") && !note.contains("進度文字") && !note.contains("排版"));
        }
        assert!(copy_detail(None, None, (0, 0), (1, 1)).contains("0/0 → 1/1"));
        let note = copy_detail(Some(64), Some(0.0), (0, 0), (0, 0));
        assert!(note.contains("取樣 64 位元組") && note.contains("最久 0.0 毫秒"));
    }

    #[test]
    fn every_observed_sync_end_has_a_start() {
        let initial = syncs();
        let workers = [(); 3].map(|_| std::thread::spawn(|| {
            for _ in 0..10_000 {
                let _sync = DiskSync::begin();
            }
        }));
        let mut last = initial;
        for _ in 0..10_000 {
            let pair = syncs();
            assert!(pair.0 >= pair.1 && pair.0 >= last.0 && pair.1 >= last.1);
            last = pair;
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert!(syncs().1 >= initial.1 + 30_000);
    }

    #[test]
    fn failed_or_empty_samples_are_not_accepted_as_low_memory_use() {
        let mut m = PROCESS_MEMORY_COUNTERS_EX {
            WorkingSetSize: 1 << 20,
            PrivateUsage: 2 << 20,
            PeakWorkingSetSize: 3 << 20,
            PageFaultCount: 123,
            ..Default::default()
        };
        assert!(sample(false, m).is_err());
        let u = sample(true, m).unwrap();
        assert_eq!((u.working, u.private, u.peak, u.faults), (1.0, 2.0, 3.0, 123));
        m.WorkingSetSize = 0;
        assert!(sample(true, m).is_err());
        m.WorkingSetSize = 1;
        m.PrivateUsage = 0;
        assert!(sample(true, m).is_err());
        let actual = own_usage().unwrap();
        assert!(actual.working > 0.0 && actual.peak >= actual.working && actual.private > 0.0);
    }
}
