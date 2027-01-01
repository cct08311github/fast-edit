//! The benchmark posts one edit per key to a fresh document. Record the
//! revision on each complete frame, so coalescing cannot hide delayed keys.
use std::cell::Cell;
use std::time::Instant;

pub const KEYS: usize = 1000;

/// Use the existing upper rank, including when exactly 99% is an
/// integer number of keys: rank 199 of 200 and 991 of 1,000.
pub fn upper_p99(sorted: &[f64]) -> f64 {
    assert!(!sorted.is_empty());
    sorted[sorted.len() * 99 / 100]
}

/// A value failing the unrounded check must not look like a pass.
pub fn display_value(value: f64, limit: f64) -> String {
    let rounded = format!("{value:.1}");
    if rounded.parse::<f64>().is_ok_and(|n| (n <= limit) == (value <= limit)) {
        return rounded;
    }
    value.to_string()
}

/// Whether an access list written as SDDL holds an entry of the file's own letting
/// everyone in: one handed down by the folder (flag `ID`) does not count.
pub fn own_grant(sddl: &str) -> bool {
    // access_list requests only the DACL. Never count an entry from a trailing SACL.
    let dacl = sddl.split_once("S:").map_or(sddl, |(d, _)| d);
    dacl.split('(').skip(1).any(|entry| {
        let Some(ace) = entry.strip_suffix(')') else { return false };
        let part: Vec<_> = ace.split(';').collect();
        matches!(part[..], ["A", flags, _, _, _, "WD"] if !flags.contains("ID"))
    })
}

/// The first line a measuring child writes: what was missed, then the name of each
/// item it had no means to measure.
pub fn child_head(bad: usize, unmeasured: &[String]) -> String {
    unmeasured.iter().fold(bad.to_string(), |line, name| line + "\t" + name)
}
pub fn read_child_head(line: &str) -> Option<(usize, Vec<String>)> {
    let mut part = line.split('\t');
    Some((part.next()?.parse().ok()?, part.map(str::to_string).collect()))
}

/// The end of a report. What was not measured is listed apart from what was missed,
/// whose count stays the last line.
pub fn ending(unmeasured: &[String], bad: usize) -> String {
    let list: String = unmeasured.iter().map(|name| format!("    {name}\r\n")).collect();
    format!("\r\n未量測：{} 項\r\n{list}未達標或未完成的項目：{bad}\r\n", unmeasured.len())
}

/// A single action with a known complete frame. A stale timestamp
/// must not turn into a zero-latency sample.
pub fn action_ms(sent: Instant, handled: Instant, shown: Instant) -> Option<(f64, f64)> {
    handled.checked_duration_since(sent)?;
    let drawing = shown.checked_duration_since(handled)?;
    Some((drawing.as_secs_f64() * 1e3, (shown - sent).as_secs_f64() * 1e3))
}

/// Cycles are counters, not elapsed time. Only the current process, its
/// window thread and the aggregate system clocks are sampled.
#[derive(Default, Debug, Clone, Copy)]
pub struct Cpu {
    pub process: Option<u64>,
    pub ui: Option<u64>,
    pub system: Option<(u64, u64)>,
}

#[derive(Default, Debug, Clone, Copy)]
pub struct DrawKey {
    pub total: f64,
    pub drawing: f64,
    pub sent_cycles: Option<u64>,
    pub start: Cpu,
    pub end: Cpu,
    pub end_draw: Option<std::time::Duration>,
}

fn million(before: Option<u64>, after: Option<u64>) -> String {
    match before.zip(after).and_then(|(a, b)| b.checked_sub(a)) {
        Some(n) => format!("{:.3}", n as f64 / 1e6),
        None => "未知".into(),
    }
}

fn busy(before: Cpu, after: Cpu) -> String {
    let samples = before.system.zip(after.system).and_then(|((i, t), (j, u))| {
        Some((j.checked_sub(i)?, u.checked_sub(t)?))
    });
    match samples {
        Some((0, 0)) => "區間太短".into(),
        Some((idle, total)) if idle <= total => format!("{:.1}%", (total - idle) as f64 / total as f64 * 100.),
        _ => "未知".into(),
    }
}

/// Rank each interval independently, preserving the identity of every key.
/// Only format after all the keys have completed. Ties retain input order.
pub fn key_details(keys: &[DrawKey]) -> Vec<String> {
    if keys.is_empty() {
        return vec![];
    }
    let mut ranks = vec![Vec::new(); keys.len()];
    let mut order: Vec<_> = (0..keys.len()).collect();
    for (elapsed, p99, longest) in [(true, "送出 99%", "送出最長"), (false, "畫面 99%", "畫面最長")] {
        let ms = |i: usize| if elapsed { keys[i].total } else { keys[i].drawing };
        order.sort_by(|&a, &b| ms(a).total_cmp(&ms(b)).then(a.cmp(&b)));
        ranks[order[keys.len() * 99 / 100]].push(p99);
        ranks[order[keys.len() - 1]].push(longest);
    }
    let mut lines = vec![];
    for (i, k) in keys.iter().enumerate() {
        let mut labels = std::mem::take(&mut ranks[i]);
        if k.total > 16.0 || k.drawing > 16.0 {
            labels.push("超過 16 毫秒");
        }
        if labels.is_empty() {
            continue;
        }
        let draw = k.end_draw.map_or_else(|| "未知".into(), |d| format!("{:.3}", d.as_secs_f64() * 1e3));
        lines.push(format!(
            "第 {} 鍵（{}）送出 {:.3}，排隊 {:.3}，畫面 {:.3}，EndDraw {} 毫秒。排隊時 FastEdit {}，處理時 FastEdit {}，畫面執行緒 {} 百萬週期，處理時全機忙碌 {}",
            i + 1, labels.join("、"), k.total, k.total - k.drawing, k.drawing, draw,
            million(k.sent_cycles, k.start.process), million(k.start.process, k.end.process),
            million(k.start.ui, k.end.ui), busy(k.start, k.end)
        ));
    }
    lines
}

/// One-based line and zero-based byte offset in the repeated UTF-8 test
/// block. Compute both independently of the application's line index.
pub fn middle(block: &str, len: u64) -> Option<(u64, u64)> {
    let bytes = block.len() as u64;
    if !block.ends_with('\n') || !len.is_multiple_of(bytes) {
        return None;
    }
    let rows = block.lines().count() as u64;
    let line = (len / bytes) * rows / 2;
    let before = line.checked_sub(1)?;
    let prefix = block.split_inclusive('\n').take((before % rows) as usize).map(str::len).sum::<usize>();
    Some((line, (before / rows) * bytes + prefix as u64))
}

/// The text row must be visible, regardless of the blink phase of the caret.
pub fn in_view(caret: Option<(f32, f32)>, left: f32, right: f32, top: f32, body: f32, line: f32) -> bool {
    caret.is_some_and(|(x, y)| x >= left && x < right && y >= top && line > 0.0 && y + line <= top + body)
}

/// Layout work between the first key and the final complete frame.
#[derive(Clone, Copy, Default)]
pub struct Layouts {
    pub units: [u64; 2],
    pub trims: usize,
    pub slowest: std::time::Duration,
    pub rows: usize,
    pub slots: usize,
}

impl Layouts {
    pub fn trim_report(&self) -> String {
        if self.trims == 0 {
            return "打字期間未整理排版快取".into();
        }
        format!(
            "打字期間整理排版快取 {} 次，最久 {:.3} 毫秒，該次移出 {} 列、{} 個已使用的排版快取項目（時間含項目計數）",
            self.trims, self.slowest.as_secs_f64() * 1e3, self.rows, self.slots
        )
    }
}

thread_local! {
    static LAYOUTS: Cell<Layouts> = Cell::default();
}

pub fn record_piece(units: usize, reused: bool) {
    LAYOUTS.with(|counts| {
        let mut n = counts.get();
        n.units[usize::from(reused)] += units as u64;
        counts.set(n);
    });
}

pub fn record_trim(elapsed: std::time::Duration, rows: usize, slots: usize) {
    LAYOUTS.with(|counts| {
        let mut n = counts.get();
        n.trims += 1;
        if n.trims == 1 || elapsed > n.slowest {
            (n.slowest, n.rows, n.slots) = (elapsed, rows, slots);
        }
        counts.set(n);
    });
}

pub fn take_layouts() -> Layouts {
    LAYOUTS.with(Cell::take)
}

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

    pub fn shown(&mut self, document: (u64, u64), revision: u64, now: Instant, visible: bool) {
        let previous = self.frames.last().map_or(0, |&(n, _)| n);
        let n = revision.checked_sub(self.initial).unwrap_or(u64::MAX);
        if self.invalid || document != self.document || n < previous as u64 || n > KEYS as u64 {
            self.invalid = true;
        } else if visible && n > previous as u64 {
            self.frames.push((n as usize, now));
        }
    }

    /// A revision is not visible until its own complete frame has been submitted.
    pub fn complete(&self, document: (u64, u64), revision: u64) -> bool {
        !self.invalid && self.frames.last().is_some_and(|&(n, _)| n == KEYS)
            && document == self.document && revision.checked_sub(self.initial) == Some(KEYS as u64)
    }

    /// Keep the original first-key-per-frame check as well as all the keys.
    /// Time starts before PostMessage, including time spent waiting in the queue.
    pub fn elapsed(self, sent: &[Instant], document: (u64, u64), revision: u64) -> Option<(Vec<f64>, Vec<f64>)> {
        if sent.len() != KEYS || !self.complete(document, revision) {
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

    #[test]
    fn the_two_p99_keys_do_not_trade_cpu_samples_when_sorted() {
        let mut keys = vec![DrawKey::default(); 200];
        for (i, total, drawing) in [(11, 17., 4.), (70, 21., 18.), (38, 16.5, 16.25), (17, 16.1, 4.)] {
            keys[i] = DrawKey {
                total, drawing, sent_cycles: Some(10),
                start: Cpu { process: Some(110), ui: Some(4), ..Cpu::default() },
                end: Cpu { process: Some(110 + i as u64 * 1_000_000), ui: Some(2_000_004), ..Cpu::default() },
                end_draw: Some(Duration::from_millis(3)),
            };
        }
        let report = key_details(&keys);
        let sent = report.iter().find(|line| line.contains("送出 99%")).unwrap();
        assert!(sent.contains("第 12 鍵") && sent.contains("FastEdit 11.000") && sent.contains("排隊 13.000"));
        let draw = report.iter().find(|line| line.contains("畫面 99%")).unwrap();
        assert!(draw.contains("第 39 鍵") && draw.contains("FastEdit 38.000") && draw.contains("EndDraw 3.000"));
        assert!(draw.contains("畫面執行緒 2.000"));
        assert!(report.iter().any(|line| line.contains("第 71 鍵") && line.contains("畫面最長") && line.contains("送出最長")));
        assert!(report.iter().any(|line| line.contains("第 18 鍵")));
        assert_eq!(report.len(), 4);
        assert_eq!(keys[11].drawing, 4.0);
    }

    #[test]
    fn short_or_missing_cpu_samples_are_never_shown_as_idle() {
        let key = DrawKey {
            drawing: 0.1, total: 0.2, sent_cycles: None,
            start: Cpu { process: Some(42), ui: None, system: Some((5, 10)) },
            end: Cpu { process: Some(41), ui: Some(1), system: Some((5, 10)) },
            end_draw: None,
        };
        let lines = key_details(&[key; 200]);
        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("第 199 鍵") && lines[1].contains("第 200 鍵"));
        assert!(lines[0].contains("FastEdit 未知") && lines[0].contains("畫面執行緒 未知"));
        assert!(lines[0].contains("全機忙碌 區間太短") && lines[0].contains("EndDraw 未知"));
        assert!(key_details(&[]).is_empty());
    }

    #[test]
    fn layouts_keep_the_first_slowest_trim_even_below_clock_resolution() {
        take_layouts();
        record_piece(10, false);
        record_piece(20, true);
        record_trim(Duration::ZERO, 3, 5);
        let stats = LAYOUTS.with(Cell::get);
        assert_eq!((stats.trims, stats.slowest, stats.rows, stats.slots), (1, Duration::ZERO, 3, 5));
        assert!(stats.trim_report().contains("1 次，最久 0.000 毫秒，該次移出 3 列、5 個"));
        record_trim(Duration::from_millis(2), 1, 2);
        record_trim(Duration::from_millis(2), 2, 4);
        record_trim(Duration::from_millis(1), 7, 9);
        let stats = take_layouts();
        assert_eq!((stats.trims, stats.slowest, stats.rows, stats.slots), (4, Duration::from_millis(2), 1, 2));
        assert!(stats.trim_report().contains("4 次，最久 2.000 毫秒，該次移出 1 列、2 個"));
        assert_eq!(stats.units, [10, 20]);
        let cleared = take_layouts();
        assert_eq!(cleared.trim_report(), "打字期間未整理排版快取");
        assert_eq!((cleared.units, cleared.trims, cleared.rows, cleared.slots), ([0, 0], 0, 0, 0));
    }

    #[test]
    fn rounding_cannot_hide_a_missed_deadline() {
        assert_eq!(display_value(16.0, 16.0), "16.0");
        assert_eq!(display_value(16.000001, 16.0), "16.000001");
        assert_eq!(display_value(50.02, 50.0), "50.02");
        assert_eq!(display_value(16.21, 16.0), "16.2");
        assert_eq!(display_value(1.25, 1.2), "1.25");
        assert_eq!(display_value(16.25, 16.2), "16.25");
        assert_eq!(display_value(1.18, 1.19), "1.18");
    }

    #[test]
    #[should_panic(expected = "!sorted.is_empty()")]
    fn an_empty_sample_has_no_percentile() {
        upper_p99(&[]);
    }

    #[test]
    fn the_second_slowest_of_two_hundred_keys_still_counts() {
        for (n, rank) in [(200, 199), (KEYS, 991)] {
            let times: Vec<_> = (1..=n).map(|i| i as f64).collect();
            assert_eq!(upper_p99(&times), rank as f64);
        }
    }

    #[test]
    fn only_the_files_own_entry_counts_as_a_permission_to_keep() {
        assert!(own_grant("D:(A;;FR;;;WD)(A;ID;FA;;;BA)"));
        assert!(own_grant("(A;ID;FA;;;SY)(A;;0x120089;;;WD)"));
        assert!(own_grant("D:(A;;FR;;;WD)S:(AU;FA;FA;;;WD)"));
        assert!(!own_grant("D:(A;;FR;;;BA)S:(A;;FR;;;WD)"));
        assert!(!own_grant("D:(A;;FR;;;WD"));
        for none in ["D:(A;ID;FA;;;WD)(A;ID;FA;;;BA)", "D:(D;;FR;;;WD)", "D:(A;;FA;;;BA)", "D:", ""] {
            assert!(!own_grant(none), "{none}");
        }
    }

    #[test]
    fn unmeasured_items_are_listed_apart_and_the_count_stays_last() {
        let names = vec!["甲".to_string(), "乙 之後".to_string()];
        assert_eq!(read_child_head(&child_head(2, &names)), Some((2, names.clone())));
        assert_eq!(read_child_head(&child_head(0, &[])), Some((0, vec![])));
        assert_eq!(read_child_head("x"), None);
        assert_eq!(ending(&names, 0), "\r\n未量測：2 項\r\n    甲\r\n    乙 之後\r\n未達標或未完成的項目：0\r\n");
        assert!(ending(&[], 3).ends_with("\r\n未量測：0 項\r\n未達標或未完成的項目：3\r\n"));
    }

    #[test]
    fn delayed_dispatch_is_visible_even_when_drawing_is_fast() {
        let sent = Instant::now();
        let handled = sent + Duration::from_millis(18);
        let shown = handled + Duration::from_millis(4);
        assert_eq!(action_ms(sent, handled, shown), Some((4.0, 22.0)));
        assert_eq!(action_ms(handled, sent, shown), None);
        assert_eq!(action_ms(sent, shown, handled), None);
    }

    #[test]
    fn middle_counts_complete_blocks_and_partial_lines_in_bytes() {
        let block = "中\r\nxy\r\nz\r\n";
        for n in 1..=6 {
            let all = block.repeat(n);
            let line = all.lines().count() / 2;
            let start = if line == 1 { 0 } else { all.match_indices('\n').nth(line - 2).unwrap().0 + 1 };
            assert_eq!(middle(block, all.len() as u64), Some((line as u64, start as u64)));
        }
        assert_eq!(middle("a\n", 2), None);
        assert_eq!(middle("", 0), None);
        assert_eq!(middle("x", 4), None);
        assert_eq!(middle(block, block.len() as u64 + 1), None);
    }

    #[test]
    fn clipped_lines_do_not_finish_an_edit() {
        let visible = |caret, height| in_view(caret, 10.0, 70.0, 25.0, height, 20.0);
        assert!(!visible(None, 100.0));
        for pos in [(9.0, 25.0), (70.0, 25.0), (11.0, 24.0), (69.0, 46.0)] {
            assert!(!visible(Some(pos), 40.0));
        }
        assert!(!visible(Some((20.0, 25.0)), 0.0));
        assert!(visible(Some((10.0, 45.0)), 40.0));
        let sent = times();
        let end = sent[KEYS - 1];
        let id = (5, 7);
        let mut s = KeyFrames::new(id, 0);
        s.shown(id, KEYS as u64, end, false);
        s.shown(id, KEYS as u64, end + Duration::from_millis(20), true);
        assert_eq!(s.elapsed(&sent, id, KEYS as u64).unwrap().0.last(), Some(&20.0));
    }

    #[test]
    fn switching_or_editing_after_the_last_frame_invalidates_the_sample() {
        let sent = times();
        let id = (5, 7);
        for (tab, n) in [(id, KEYS + 1), (id, KEYS - 1), ((5, 8), KEYS), ((6, 7), KEYS)] {
            let mut s = KeyFrames::new(id, 0);
            s.shown(id, KEYS as u64, sent[KEYS - 1], true);
            assert!(s.elapsed(&sent, tab, n as u64).is_none());
        }
    }

    fn times() -> Vec<Instant> {
        let start = Instant::now();
        (0..KEYS).map(|i| start + Duration::from_millis(i as u64)).collect()
    }

    #[test]
    fn only_the_last_visible_frame_finishes_the_wait_and_keeps_its_full_delay() {
        let sent = times();
        let id = (3, 4);
        let mut sample = KeyFrames::new(id, 7);
        let revision = 7 + KEYS as u64;
        let end = sent[KEYS - 1];
        sample.shown(id, revision - 1, end, true);
        sample.shown(id, revision, end, false);
        assert!(!sample.complete(id, revision));
        sample.shown(id, revision, end + Duration::from_millis(300), true);
        assert!(sample.complete(id, revision));
        assert!(!sample.complete(id, revision - 1));
        assert!(!sample.complete((3, 5), revision));
        assert_eq!(sample.elapsed(&sent, id, revision).unwrap().0.last(), Some(&300.0));
    }

    #[test]
    fn every_key_counts_even_when_one_frame_shows_several() {
        let sent = times();
        let mut sample = KeyFrames::new((3, 4), 7);
        sample.shown((3, 4), 7, sent[0], true);
        for n in (2..=KEYS).step_by(2) {
            let at = sent[n - 1] + Duration::from_millis(2);
            sample.shown((3, 4), 7 + n as u64, at, true);
            sample.shown((3, 4), 7 + n as u64, at + Duration::from_micros(50), true);
        }
        let (keys, frames) = sample.elapsed(&sent, (3, 4), 7 + KEYS as u64).unwrap();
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
            sample.shown(id, 1, sent[0], true);
            sample.shown(doc, n, sent[1], true);
            sample.shown(id, KEYS as u64, end, true);
            assert!(sample.elapsed(&sent, id, KEYS as u64).is_none());
        }
        for (n, finish, count) in [(KEYS - 1, end, KEYS), (KEYS, sent[1], KEYS), (KEYS, end, KEYS - 1)] {
            let mut sample = KeyFrames::new(id, 0);
            sample.shown(id, n as u64, finish, true);
            assert!(sample.elapsed(&sent[..count], id, KEYS as u64).is_none());
        }
    }
}
