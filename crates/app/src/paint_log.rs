//! Temporary experiment: what surrounded each slow EndDraw. Fixed rings, filled while
//! painting without allocating or writing anywhere; put into words at a segment's end.
use std::time::{Duration, Instant};

/// What happened to the target since the previous EndDraw.
pub const CREATED: u8 = 1;
pub const RESIZED: u8 = 2;
pub const SWITCHED: u8 = 4;

const SLOW: Duration = Duration::from_millis(15);
const WINDOW: Duration = Duration::from_millis(100);
/// The slow one and the six before it.
const CONTEXT: usize = 7;
const KEPT: usize = 16;

#[derive(Clone, Copy, Default)]
struct Frame {
    /// Which one since its target was made.
    nth: u32,
    /// Since the previous EndDraw ended.
    gap: Option<Duration>,
    /// How many ended in the 100 ms before this one began.
    recent: u16,
    events: u8,
    took: Duration,
}

pub struct Log {
    ends: [Option<Instant>; 256],
    frames: [Frame; CONTEXT],
    all: usize,
    nth: u32,
    events: u8,
    /// In this segment.
    painted: u32,
    slow: u32,
    kept: [([Frame; CONTEXT], usize); KEPT],
}

impl Log {
    pub fn new() -> Self {
        Self {
            ends: [None; 256],
            frames: [Frame::default(); CONTEXT],
            all: 0,
            nth: 0,
            events: 0,
            painted: 0,
            slow: 0,
            kept: [([Frame::default(); CONTEXT], 0); KEPT],
        }
    }

    pub fn event(&mut self, event: u8) {
        self.events |= event;
        if event & (CREATED | SWITCHED) != 0 {
            self.nth = 0;
        }
    }

    pub fn frame(&mut self, start: Instant, end: Instant) {
        let len = self.ends.len();
        let last = self.all.checked_sub(1).and_then(|i| self.ends[i % len]);
        let recent = self.ends.iter().flatten().filter(|&&e| start.saturating_duration_since(e) <= WINDOW).count();
        self.nth += 1;
        let frame = Frame {
            nth: self.nth,
            gap: last.map(|e| start.saturating_duration_since(e)),
            recent: recent as u16,
            events: std::mem::take(&mut self.events),
            took: end.saturating_duration_since(start),
        };
        self.ends[self.all % len] = Some(end);
        self.frames[self.all % CONTEXT] = frame;
        self.all += 1;
        self.painted += 1;
        if frame.took > SLOW {
            if let Some((context, n)) = self.kept.get_mut(self.slow as usize) {
                // Newest first.
                *n = self.all.min(CONTEXT);
                for (back, f) in context.iter_mut().take(*n).enumerate() {
                    *f = self.frames[(self.all - 1 - back) % CONTEXT];
                }
            }
            self.slow += 1;
        }
    }

    /// The segment so far, one line each, and the start of a new one.
    pub fn take(&mut self) -> String {
        use std::fmt::Write;
        let mut s = format!("\r\n    EndDraw 本段 {} 張，超過 15 毫秒 {} 張", self.painted, self.slow);
        if self.slow as usize > KEPT {
            let _ = write!(s, "（只列前 {KEPT} 張）");
        }
        for (context, n) in &self.kept[..(self.slow as usize).min(KEPT)] {
            for (back, f) in context[..*n].iter().enumerate() {
                let head = if back == 0 { "SLOW".to_string() } else { format!("  之前 {back}") };
                let gap = f.gap.map_or("無".to_string(), |g| format!("{:.1} 毫秒", g.as_secs_f64() * 1e3));
                let events: Vec<&str> = [(CREATED, "建立目標"), (RESIZED, "Resize"), (SWITCHED, "切換目標")]
                    .iter()
                    .filter(|e| f.events & e.0 != 0)
                    .map(|e| e.1)
                    .collect();
                let events = if events.is_empty() { "無".to_string() } else { events.join("+") };
                let _ = write!(
                    s,
                    "\r\n    {head}：目標第 {} 張，距上次 {gap}，之前 100 毫秒內 {} 張，事件 {events}，EndDraw {:.1} 毫秒",
                    f.nth,
                    f.recent,
                    f.took.as_secs_f64() * 1e3
                );
            }
        }
        (self.painted, self.slow) = (0, 0);
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_frame_comes_with_the_six_before_it() {
        let origin = Instant::now();
        let at = |ms: u64| origin + Duration::from_millis(ms);
        let mut log = Log::new();
        log.event(CREATED);
        for i in 0..9 {
            log.frame(at(i * 30), at(i * 30 + 1));
        }
        log.event(RESIZED);
        log.frame(at(1000), at(1053));
        let text = log.take();
        let lines: Vec<&str> = text.split("\r\n").skip(1).collect();
        assert_eq!(lines.len(), 1 + CONTEXT);
        assert_eq!(lines[0], "    EndDraw 本段 10 張，超過 15 毫秒 1 張");
        assert_eq!(lines[1], "    SLOW：目標第 10 張，距上次 759.0 毫秒，之前 100 毫秒內 0 張，事件 Resize，EndDraw 53.0 毫秒");
        assert_eq!(lines[2], "      之前 1：目標第 9 張，距上次 29.0 毫秒，之前 100 毫秒內 3 張，事件 無，EndDraw 1.0 毫秒");
        // A new segment counts from nothing, and the target goes on.
        log.event(SWITCHED);
        log.frame(at(1060), at(1076));
        let text = log.take();
        assert!(text.contains("本段 1 張") && text.contains("目標第 1 張，距上次 7.0 毫秒，之前 100 毫秒內 1 張，事件 切換目標"));
        assert_eq!(log.take(), "\r\n    EndDraw 本段 0 張，超過 15 毫秒 0 張");
    }

    #[test]
    fn only_the_first_slow_frames_are_listed() {
        let origin = Instant::now();
        let mut log = Log::new();
        for i in 0..KEPT as u64 + 3 {
            let start = origin + Duration::from_millis(i * 100);
            log.frame(start, start + Duration::from_millis(20));
        }
        let text = log.take();
        assert!(text.contains("超過 15 毫秒 19 張（只列前 16 張）"));
        assert_eq!(text.matches("SLOW").count(), KEPT);
    }
}
