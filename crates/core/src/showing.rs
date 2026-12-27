//! While a frame is being handed to the screen, loads that touch much new memory at once wait.
//! Those page faults are suspected of holding up the drawing.
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// Longest wait while frames keep being handed over, so a stuck screen cannot stop a load.
pub const SHOW_LIMIT: Duration = Duration::from_millis(100);

static SHOWING: AtomicUsize = AtomicUsize::new(0);

/// Temporary experiment: the measuring build can turn the waiting off.
#[cfg(feature = "bench")]
pub static TRY_YIELD: AtomicBool = AtomicBool::new(true);

#[cfg(test)]
thread_local! {
    /// Lets a test hold a load for as long as it needs.
    pub(crate) static TEST_LIMIT: std::cell::Cell<Duration> = const { std::cell::Cell::new(SHOW_LIMIT) };
}

/// Held by the screen while it hands a frame over.
pub struct Showing(());

impl Showing {
    pub fn start() -> Showing {
        SHOWING.fetch_add(1, Ordering::Relaxed);
        Showing(())
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        SHOWING.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Call before each batch of a load. `waiting` carries the start of one busy
/// period across batches: the limit is for the period, not for every batch.
pub(crate) fn let_screen_show(cancel: &AtomicBool, waiting: &mut Option<Instant>) {
    #[cfg(feature = "bench")]
    if !TRY_YIELD.load(Ordering::Relaxed) {
        return;
    }
    #[cfg(test)]
    let limit = TEST_LIMIT.get();
    #[cfg(not(test))]
    let limit = SHOW_LIMIT;
    while !cancel.load(Ordering::Relaxed) {
        if SHOWING.load(Ordering::Relaxed) == 0 {
            *waiting = None;
            return;
        }
        if waiting.get_or_insert_with(Instant::now).elapsed() >= limit {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
