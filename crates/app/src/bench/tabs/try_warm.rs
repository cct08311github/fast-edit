//! Temporary experiment: the 100 file and session measurements once in a new process,
//! with the added warm-up or without it (FE_TRY_WARM, read where the warm-up runs).
use super::*;

// No spaces: the workflow splits the line at them.
const NAMES: [&str; 10] = [
    "開啟停頓", "開啟EndDraw", "開啟分頁錯誤", "切換停頓", "切換EndDraw", "切換分頁錯誤",
    "還原停頓", "還原EndDraw", "還原分頁錯誤", "背景完成",
];
type Sample = [Option<f64>; NAMES.len()];

pub(in crate::bench) fn run(r: &mut Report, dir: &Path, on: bool) -> Result<(), String> {
    // Everything painted until now, the switch to the card among it.
    let (_, start) = stall();
    let (prepared, first) = call(|a| (a.gfx.card.log.prepared_ms, a.gfx.card.log.frame_ms));
    let mut one = Report::default();
    let done = super::memory::run(&mut one, dir).and_then(|_| super::session::run(&mut one, dir));
    let shown: Vec<String> = NAMES
        .iter()
        .zip(read(&one.text))
        .map(|(name, v)| format!("{name}={}", v.map_or("無".into(), |v| format!("{v:.1}"))))
        .collect();
    r.line(&format!(
        "TRY {} 暖機={prepared:.1} 換後第一張={first:.1} {}",
        if on { "on" } else { "off" },
        shown.join(" ")
    ));
    r.line(&format!("啟動段的細節：{start}"));
    r.text += &one.text;
    // A long stall is what is being studied. Anything else that fails still counts.
    r.bad += one.text.lines().filter(|l| l.starts_with("未達") && !l.contains("畫面最長停頓")).count();
    done
}

/// The number that follows `key`.
fn after(line: &str, key: &str) -> Option<f64> {
    let rest = line.split_once(key)?.1;
    rest[..rest.find(|c: char| !c.is_ascii_digit() && c != '.').unwrap_or(rest.len())].parse().ok()
}

/// Takes the numbers out of one run's report.
fn read(text: &str) -> Sample {
    let mut s: Sample = [None; NAMES.len()];
    // Where the next stall detail belongs.
    let mut phase = 0;
    for line in text.lines() {
        if let Some(ms) = after(line, "開啟期間畫面最長停頓：") {
            (phase, s[0]) = (0, Some(ms));
        } else if let Some(ms) = after(line, "切換與重讀期間畫面最長停頓：") {
            (phase, s[3]) = (3, Some(ms));
        } else if let Some(ms) = after(line, "還原期間畫面最長停頓：") {
            (phase, s[6]) = (6, Some(ms));
        } else if line.contains("最長停頓的細節") {
            // A lost target gives two attempts; the longer one is kept.
            s[phase + 1] = line.split("EndDraw ").skip(1).filter_map(|v| after(v, "")).reduce(f64::max);
            s[phase + 2] = after(line, "程序分頁錯誤 ");
        } else if let Some(ms) = after(line, "一次開啟至背景工作完成 ") {
            s[9] = Some(ms);
        }
    }
    s
}
