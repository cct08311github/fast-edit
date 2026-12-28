//! A request that comes again is answered as the first time and is not done
//! twice. Only answers that leave something done, or possibly done, are kept.
use fast_protocol::{Answer, Code};
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const ENTRIES: usize = 256;
pub(super) const KEEP: Duration = Duration::from_secs(600);
/// All kept answers together.
pub(super) const BYTES: usize = 1 << 20;

/// What those who wait for the first of its kind are told.
#[derive(Default)]
struct Outcome {
    answer: Mutex<Option<Answer>>,
    ready: Condvar,
}

impl Outcome {
    fn wait(&self, until: Instant) -> Answer {
        let answer = self.answer.lock().unwrap_or_else(|e| e.into_inner());
        let left = until.saturating_duration_since(Instant::now());
        let (answer, _) = self.ready.wait_timeout_while(answer, left, |a| a.is_none()).unwrap_or_else(|e| e.into_inner());
        answer.clone().unwrap_or_else(|| Code::NO_ANSWER.into())
    }
}

struct Entry {
    id: String,
    digest: [u8; 32],
    outcome: Arc<Outcome>,
    // When it was answered and how long the answer is. None while being done.
    done: Option<(Instant, usize)>,
}

pub(super) struct Replay {
    // Answered entries are in the order in which they were answered.
    entries: Mutex<VecDeque<Entry>>,
    keep: Duration,
    bytes: usize,
}

impl Replay {
    pub(super) const fn new(keep: Duration, bytes: usize) -> Self {
        Self { entries: Mutex::new(VecDeque::new()), keep, bytes }
    }

    fn lock(&self) -> MutexGuard<'_, VecDeque<Entry>> {
        self.entries.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Without a digest a request cannot be told from another, so it is not
    /// done. `until` bounds only the wait for one that is still being done.
    /// Nothing is locked while `act` runs.
    pub(super) fn run(&self, id: &str, digest: Option<[u8; 32]>, until: Instant, act: impl FnOnce() -> Answer) -> Answer {
        let Some(digest) = digest else { return Code::BUSY.into() };
        let outcome = {
            let mut entries = self.lock();
            entries.retain(|e| e.done.is_none_or(|(at, _)| at.elapsed() < self.keep));
            if let Some(first) = entries.iter().find(|e| e.id == id) {
                if first.digest != digest {
                    return Code::MALFORMED.into();
                }
                let outcome = first.outcome.clone();
                drop(entries);
                return outcome.wait(until);
            }
            if entries.len() >= ENTRIES {
                let Some(oldest) = entries.iter().position(|e| e.done.is_some()) else { return Code::BUSY.into() };
                entries.remove(oldest);
            }
            let outcome = Arc::new(Outcome::default());
            entries.push_back(Entry { id: id.to_owned(), digest, outcome: outcome.clone(), done: None });
            outcome
        };
        let mut running = Running { replay: self, outcome, answer: None };
        let answer = act();
        running.answer = Some(answer.clone());
        answer
    }

    #[cfg(all(windows, test))]
    pub(super) fn clear(&self) {
        self.lock().retain(|e| e.done.is_none());
    }
}

/// Settles the entry however the action ends.
struct Running<'a> {
    replay: &'a Replay,
    outcome: Arc<Outcome>,
    answer: Option<Answer>,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let mut entries = self.replay.lock();
        if let Some(mut entry) = entries.iter().position(|e| Arc::ptr_eq(&e.outcome, &self.outcome)).and_then(|i| entries.remove(i)) {
            // A refusal did nothing, so the same request may be tried again.
            if let Some(answer) = self.answer.as_ref().filter(|a| matches!(a.code, Code::TAKEN | Code::NO_ANSWER)) {
                entry.done = Some((Instant::now(), answer.to_text(&entry.id).len()));
                entries.push_back(entry);
                let mut total: usize = entries.iter().filter_map(|e| e.done).map(|(_, len)| len).sum();
                while total > self.replay.bytes {
                    let Some(oldest) = entries.iter().position(|e| e.done.is_some()) else { break };
                    total -= entries.remove(oldest).and_then(|e| e.done).map_or(0, |(_, len)| len);
                }
            }
        }
        // Without an answer the action did not return: what it did is unknown.
        let answer = self.answer.take().unwrap_or_else(|| Code::NO_ANSWER.into());
        *self.outcome.answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(answer);
        self.outcome.ready.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const A: Option<[u8; 32]> = Some([1; 32]);
    const B: Option<[u8; 32]> = Some([2; 32]);

    fn soon() -> Instant {
        Instant::now() + Duration::from_secs(30)
    }

    fn replay() -> Replay {
        Replay::new(KEEP, BYTES)
    }

    /// The answer, and whether the action ran.
    fn ask(r: &Replay, id: &str, digest: Option<[u8; 32]>, code: Code) -> (Code, bool) {
        let mut ran = false;
        let answer = r.run(id, digest, soon(), || {
            ran = true;
            code.into()
        });
        (answer.code, ran)
    }

    #[test]
    fn a_repeat_gets_the_first_answer_and_is_not_done() {
        let r = replay();
        let first = Answer::with(serde_json::Map::from_iter([("followed".into(), 1.into())]));
        assert_eq!(r.run("a", A, soon(), || first.clone()), first);
        assert_eq!(r.run("a", A, soon(), || panic!("done twice")), first);
        assert_eq!(ask(&r, "a", A, Code::BUSY), (Code::TAKEN, false));
        assert_eq!(ask(&r, "b", A, Code::TAKEN), (Code::TAKEN, true));
        assert_eq!(ask(&r, "c", A, Code::NO_ANSWER), (Code::NO_ANSWER, true));
        assert_eq!(ask(&r, "c", A, Code::TAKEN), (Code::NO_ANSWER, false));
    }

    #[test]
    fn the_same_id_with_other_content_is_refused_and_nothing_runs_without_a_digest() {
        let r = replay();
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, true));
        assert_eq!(ask(&r, "a", B, Code::TAKEN), (Code::MALFORMED, false));
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, false));
        assert_eq!(ask(&r, "b", None, Code::TAKEN), (Code::BUSY, false));
        assert_eq!(ask(&r, "b", A, Code::TAKEN), (Code::TAKEN, true));
    }

    #[test]
    fn a_refused_request_may_be_tried_again() {
        let r = replay();
        for code in [Code::BUSY, Code::PATH, Code::CHECK_FAILED, Code::ACTION] {
            assert_eq!(ask(&r, "a", A, code), (code, true));
        }
        // Nothing of the refused one is left, not even its content.
        assert_eq!(ask(&r, "a", B, Code::TAKEN), (Code::TAKEN, true));
    }

    /// Starts `n` repeats of a request that is being done, then lets the first
    /// end with `code`. Returns what the repeats were told.
    fn while_running(r: &Replay, n: usize, code: Code) -> Vec<Code> {
        let (release, held) = mpsc::channel::<()>();
        let (started, running) = mpsc::channel();
        std::thread::scope(|s| {
            let first = s.spawn(move || {
                r.run("a", A, soon(), || {
                    started.send(()).unwrap();
                    held.recv().unwrap();
                    code.into()
                })
            });
            running.recv().unwrap();
            let repeats: Vec<_> = (0..n).map(|_| s.spawn(move || r.run("a", A, soon(), || panic!("done twice")))).collect();
            // Each waiter holds the outcome, besides the entry and the runner.
            while Arc::strong_count(&r.lock()[0].outcome) < n + 2 {
                std::thread::yield_now();
            }
            release.send(()).unwrap();
            assert_eq!(first.join().unwrap().code, code);
            repeats.into_iter().map(|t| t.join().unwrap().code).collect()
        })
    }

    #[test]
    fn two_at_once_are_done_once_and_both_get_the_answer_even_a_refusal() {
        assert_eq!(while_running(&replay(), 2, Code::TAKEN), [Code::TAKEN; 2]);
        let r = replay();
        assert_eq!(while_running(&r, 2, Code::BUSY), [Code::BUSY; 2]);
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, true));
    }

    #[test]
    fn a_repeat_does_not_wait_past_its_time() {
        let r = replay();
        let answer = r.run("a", A, soon(), || {
            let repeat = r.run("a", A, Instant::now() + Duration::from_millis(30), || panic!("done twice"));
            assert_eq!(repeat.code, Code::NO_ANSWER);
            Code::TAKEN.into()
        });
        assert_eq!(answer.code, Code::TAKEN);
        assert_eq!(ask(&r, "a", A, Code::BUSY), (Code::TAKEN, false));
    }

    #[test]
    fn a_panic_leaves_no_entry_and_wakes_the_waiting() {
        let r = replay();
        let (started, running) = mpsc::channel();
        let (release, held) = mpsc::channel::<()>();
        std::thread::scope(|s| {
            let r = &r;
            let first = s.spawn(move || {
                r.run("a", A, soon(), || {
                    started.send(()).unwrap();
                    held.recv().unwrap();
                    panic!("test")
                })
            });
            running.recv().unwrap();
            let repeat = s.spawn(move || r.run("a", A, soon(), || panic!("done twice")));
            while Arc::strong_count(&r.lock()[0].outcome) < 3 {
                std::thread::yield_now();
            }
            release.send(()).unwrap();
            assert!(first.join().is_err());
            assert_eq!(repeat.join().unwrap().code, Code::NO_ANSWER);
        });
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, true));
    }

    #[test]
    fn kept_answers_expire() {
        assert_eq!(KEEP, Duration::from_secs(600));
        let r = Replay::new(Duration::ZERO, BYTES);
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, true));
        assert_eq!(ask(&r, "a", B, Code::TAKEN), (Code::TAKEN, true));
        // One that is still being done does not.
        r.run("c", A, soon(), || {
            assert_eq!(r.run("c", A, Instant::now(), || panic!("done twice")).code, Code::NO_ANSWER);
            Code::TAKEN.into()
        });
    }

    #[test]
    fn the_oldest_answer_makes_room_but_nothing_that_is_being_done() {
        let r = replay();
        r.run("running", A, soon(), || {
            for n in 0..ENTRIES - 1 {
                assert_eq!(ask(&r, &n.to_string(), A, Code::TAKEN), (Code::TAKEN, true));
            }
            assert_eq!(ask(&r, "one more", A, Code::TAKEN), (Code::TAKEN, true));
            assert_eq!(r.lock().len(), ENTRIES);
            assert_eq!(ask(&r, "1", A, Code::TAKEN), (Code::TAKEN, false));
            assert_eq!(ask(&r, "0", A, Code::BUSY), (Code::BUSY, true));
            assert_eq!(r.run("running", A, Instant::now(), || panic!("done twice")).code, Code::NO_ANSWER);
            Code::TAKEN.into()
        });

        fn fill(r: &Replay, n: usize) {
            if n == ENTRIES {
                assert_eq!(ask(r, "one more", A, Code::TAKEN), (Code::BUSY, false));
                return;
            }
            r.run(&n.to_string(), A, soon(), || {
                fill(r, n + 1);
                Code::TAKEN.into()
            });
        }
        fill(&replay(), 0);
    }

    #[test]
    fn kept_answers_are_bounded_in_size() {
        let size = Answer::from(Code::TAKEN).to_text("a").len();
        let r = Replay::new(KEEP, 2 * size);
        for id in ["a", "b", "c"] {
            assert_eq!(ask(&r, id, A, Code::TAKEN), (Code::TAKEN, true));
        }
        assert_eq!(ask(&r, "b", A, Code::TAKEN), (Code::TAKEN, false));
        assert_eq!(ask(&r, "c", A, Code::TAKEN), (Code::TAKEN, false));
        assert_eq!(ask(&r, "a", A, Code::TAKEN), (Code::TAKEN, true));
    }
}
