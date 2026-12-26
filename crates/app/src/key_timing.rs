//! The benchmark posts one edit per key to a fresh document. Record the
//! revision on each complete frame, so coalescing cannot hide delayed keys.
use std::time::Instant;

pub const KEYS: usize = 1000;

pub struct KeyFrames {
    document: (u64, u64),
    initial: u64,
    frames: Vec<(usize, Instant)>,
    invalid: bool,
}

impl KeyFrames {
    pub fn new(document: (u64, u64), initial: u64) -> Self {
        Self { document, initial, frames: Vec::with_capacity(KEYS), invalid: false }
    }

    pub fn shown(&mut self, document: (u64, u64), revision: u64, now: Instant) {
        let previous = self.frames.last().map_or(0, |&(n, _)| n);
        let n = revision.checked_sub(self.initial).unwrap_or(u64::MAX);
        if self.invalid || document != self.document || n < previous as u64 || n > KEYS as u64 {
            self.invalid = true;
        } else if n > previous as u64 {
            self.frames.push((n as usize, now));
        }
    }

    /// Keep the original first-key-per-frame check as well as all the keys.
    /// Time starts before PostMessage, including time spent waiting in the queue.
    pub fn elapsed(self, sent: &[Instant]) -> Option<(Vec<f64>, Vec<f64>)> {
        if self.invalid || sent.len() != KEYS || self.frames.last()?.0 != KEYS {
            return None;
        }
        let mut keys = Vec::with_capacity(KEYS);
        let mut first = Vec::with_capacity(self.frames.len());
        for (n, at) in self.frames {
            let start = keys.len();
            for &t in &sent[start..n] {
                keys.push(at.checked_duration_since(t)?.as_secs_f64() * 1e3);
            }
            first.push(keys[start]);
        }
        Some((keys, first))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn times() -> Vec<Instant> {
        let start = Instant::now();
        (0..KEYS).map(|i| start + Duration::from_millis(i as u64)).collect()
    }

    #[test]
    fn every_key_counts_even_when_one_frame_shows_several() {
        let sent = times();
        let mut sample = KeyFrames::new((3, 4), 7);
        sample.shown((3, 4), 7, sent[0]);
        for n in (2..=KEYS).step_by(2) {
            let at = sent[n - 1] + Duration::from_millis(2);
            sample.shown((3, 4), 7 + n as u64, at);
            sample.shown((3, 4), 7 + n as u64, at + Duration::from_micros(50));
        }
        let (keys, frames) = sample.elapsed(&sent).unwrap();
        assert_eq!(keys, [3.0, 2.0].repeat(KEYS / 2));
        assert_eq!(frames, vec![3.0; KEYS / 2]);
    }

    #[test]
    fn a_missing_key_wrong_document_or_inconsistent_time_invalidates_the_sample() {
        let sent = times();
        let end = sent[KEYS - 1];
        let id = (2, 5);
        for (doc, n) in [((1, 5), 1), ((2, 6), 1), (id, 0), (id, KEYS as u64 + 1)] {
            let mut sample = KeyFrames::new(id, 0);
            sample.shown(id, 1, sent[0]);
            sample.shown(doc, n, sent[1]);
            sample.shown(id, KEYS as u64, end);
            assert!(sample.elapsed(&sent).is_none());
        }
        for (n, finish, count) in [(KEYS - 1, end, KEYS), (KEYS, sent[1], KEYS), (KEYS, end, KEYS - 1)] {
            let mut sample = KeyFrames::new(id, 0);
            sample.shown(id, n as u64, finish);
            assert!(sample.elapsed(&sent[..count]).is_none());
        }
    }
}
