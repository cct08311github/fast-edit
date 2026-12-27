//! Temporary experiment: the 100 file measurement again and again in one process,
//! with loads giving way to the screen on every second run.
use super::*;
use fastedit_core::showing::TRY_YIELD;

const RUNS: usize = 40;
const NAMES: [&str; 7] = ["開啟停頓", "開啟 EndDraw", "開啟分頁錯誤", "切換停頓", "切換 EndDraw", "切換分頁錯誤", "背景完成"];
type Sample = [Option<f64>; NAMES.len()];

pub(in crate::bench) fn run(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head(&format!("對照實驗：背景載入讓步，{RUNS} 次，單位毫秒"));
    let mut groups: [Vec<Sample>; 2] = Default::default();
    let done = (1..=RUNS).try_for_each(|n| {
        let on = n % 2 == 0;
        TRY_YIELD.store(on, Ordering::Relaxed);
        gone(dir)?;
        let mut one = Report::default();
        let measured = super::memory::run(&mut one, dir);
        if measured.is_err() {
            r.text += &one.text;
        }
        measured?;
        let sample = read(&one.text);
        let shown: Vec<String> = NAMES.iter().zip(sample).map(|(name, v)| format!("{name} {}", number(v))).collect();
        r.line(&format!("TRY {} 第 {n} 次：{}", group(on), shown.join("，")));
        // A long stall is what is being studied. Anything else that fails still counts.
        for line in one.text.lines().filter(|l| l.starts_with("未達") && !l.contains("畫面最長停頓")) {
            r.bad += 1;
            r.line(line);
        }
        if [sample[0], sample[3]].into_iter().flatten().any(|ms| ms > 50.0) {
            for line in one.text.lines().filter(|l| l.contains("最長停頓的細節")) {
                r.line(line);
            }
        }
        groups[on as usize].push(sample);
        Ok::<(), String>(())
    });
    TRY_YIELD.store(true, Ordering::Relaxed);
    done?;
    for (column, name) in NAMES.iter().enumerate() {
        for (on, samples) in groups.iter().enumerate() {
            let v: Vec<f64> = samples.iter().filter_map(|s| s[column]).collect();
            if v.is_empty() {
                r.line(&format!("TRY {} {name}：沒有數字", group(on == 1)));
                continue;
            }
            let most = v.iter().copied().fold(0.0, f64::max);
            let over = if name.contains("停頓") || name.contains("EndDraw") {
                format!("，超過 50 毫秒 {} 次", v.iter().filter(|&&ms| ms > 50.0).count())
            } else {
                String::new()
            };
            r.line(&format!("TRY {} {name}：{} 個，中位數 {:.1}，最大 {most:.1}{over}", group(on == 1), v.len(), median(v.clone())));
        }
    }
    Ok(())
}

fn group(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

fn number(v: Option<f64>) -> String {
    v.map_or("無".into(), |v| format!("{v:.1}"))
}

/// The measurement removes its files on close; the next run needs the names again.
fn gone(dir: &Path) -> Result<(), String> {
    let since = Instant::now();
    loop {
        let mut left = std::fs::read_dir(dir).map_err(|e| e.to_string())?;
        if !left.any(|f| f.is_ok_and(|f| f.file_name().to_string_lossy().starts_with("fe-memory-"))) {
            return Ok(());
        }
        if since.elapsed() > Duration::from_secs(30) {
            return Err("上一次的量測檔沒有消失".into());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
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
        } else if line.contains("最長停頓的細節") {
            // A lost target gives two attempts; the longer one is kept.
            s[phase + 1] = line.split("EndDraw ").skip(1).filter_map(|v| after(v, "")).reduce(f64::max);
            s[phase + 2] = after(line, "程序分頁錯誤 ");
        } else if let Some(ms) = after(line, "一次開啟至背景工作完成 ") {
            s[6] = Some(ms);
        }
    }
    s
}
