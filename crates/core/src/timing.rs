//! Numbers about time: what a measurement reports, and (for the window) how long
//! something waits.

use std::time::{Duration, Instant};

const RETRY: Duration = Duration::from_secs(5);
const RETRY_MOST: Duration = Duration::from_secs(30);

/// How long to hold back writing again after it has failed, longer each time.
#[derive(Clone, Copy, Default)]
pub struct Retry {
    at: Option<Instant>,
    wait: Duration,
}

impl Retry {
    pub fn blocked(&self, now: Instant) -> bool {
        self.at.is_some_and(|t| now.duration_since(t) < self.wait)
    }
    pub fn failed(&mut self, now: Instant) {
        self.wait = if self.wait.is_zero() { RETRY } else { (self.wait * 2).min(RETRY_MOST) };
        self.at = Some(now);
    }
    pub fn succeeded(&mut self) {
        *self = Self::default();
    }
    /// The person asked for something: that does not wait.
    pub fn asked(&mut self) {
        self.at = None;
    }
}

/// A question nobody asked for by hand waits for this long without typing, so that the
/// next key is not taken for its answer.
pub const QUIET: Duration = Duration::from_millis(700);
/// The longest the first of several failures to open waits for the rest.
pub const GATHER: Duration = Duration::from_secs(1);
/// How soon to look again at what has no known end, such as composing.
pub const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// What decides whether a waiting question may be put now.
#[derive(Clone, Copy, Default)]
pub struct Waiting {
    /// It comes from a background result, not from something the person just did.
    pub background: bool,
    /// Since the latest keyboard input; `None` if there has been none.
    pub since_key: Option<Duration>,
    /// An input method is composing.
    pub composing: bool,
    /// Since the first failure in it, for a list that more may still be added to.
    pub gathering: Option<Duration>,
}

/// How much longer the question has to wait; zero means now.
pub fn hold(w: Waiting) -> Duration {
    if !w.background {
        return Duration::ZERO;
    }
    if w.composing {
        return LOOK_AGAIN;
    }
    let quiet = w.since_key.map_or(Duration::ZERO, |t| QUIET.saturating_sub(t));
    quiet.max(w.gathering.map_or(Duration::ZERO, |t| GATHER.saturating_sub(t)))
}

/// The middle value; of an even number, the higher of the two in the middle.
pub fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_failures_wait_longer_until_one_succeeds() {
        let (mut r, start) = (Retry::default(), Instant::now());
        assert!(!r.blocked(start));
        for wait in [5, 10, 20, 30, 30] {
            r.failed(start);
            assert!(r.blocked(start + Duration::from_secs(wait) - Duration::from_millis(1)), "{wait}");
            assert!(!r.blocked(start + Duration::from_secs(wait)), "{wait}");
        }
        r.asked();
        assert!(!r.blocked(start));
        r.succeeded();
        r.failed(start);
        assert!(!r.blocked(start + Duration::from_secs(5)));
    }

    #[test]
    fn questions_from_the_background_wait_for_a_pause_in_typing() {
        let ms = Duration::from_millis;
        let back = Waiting { background: true, ..Default::default() };
        assert_eq!(hold(back), Duration::ZERO);
        assert_eq!(hold(Waiting { since_key: Some(ms(0)), ..back }), ms(700));
        assert_eq!(hold(Waiting { since_key: Some(ms(650)), ..back }), ms(50));
        assert_eq!(hold(Waiting { since_key: Some(ms(700)), ..back }), ms(0));
        assert_eq!(hold(Waiting { since_key: Some(ms(9000)), composing: true, ..back }), LOOK_AGAIN);
        assert_eq!(hold(Waiting { gathering: Some(ms(100)), ..back }), ms(900));
        assert_eq!(hold(Waiting { gathering: Some(ms(100)), since_key: Some(ms(0)), ..back }), ms(900));
        assert_eq!(hold(Waiting { gathering: Some(ms(1500)), ..back }), ms(0));
        // Asked for by hand: at once, whatever is going on.
        let by_hand = Waiting { background: false, since_key: Some(ms(0)), composing: true, gathering: Some(ms(0)) };
        assert_eq!(hold(by_hand), Duration::ZERO);
    }

    #[test]
    fn one_slow_run_in_three_does_not_decide_but_two_do() {
        assert_eq!(median(vec![1053.0, 712.0, 300.0]), 712.0);
        assert_eq!(median(vec![1053.0, 1100.0, 300.0]), 1053.0);
        assert_eq!(median(vec![1.0, 2.0]), 2.0);
        assert_eq!(median(vec![]), 0.0);
    }
}
