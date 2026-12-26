//! Switching, typing and scrolling with 200 tabs, memory with 100 larger files, and session restore.
use super::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;

mod memory;
mod session;

fn activity(a: &App) -> (u64, u64) {
    (a.stats.paints, a.stats.job_timers)
}

fn open_batch(a: &mut App, paths: Vec<PathBuf>) -> (u64, u64) {
    let before = activity(a);
    a.open_now(paths);
    // Never count the last frame from the preceding test as this one.
    a.stats.shown = None;
    a.stats.want = Some(|a| a.tab().buf.path.is_some() && a.tab().buf.wanted.is_none());
    before
}

fn opening_report(r: &mut Report, before: (u64, u64)) {
    let ((pause, detail), (paints, timers)) = call(|a| (take_stall(a), activity(a)));
    r.check("開啟期間畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    r.line(&format!("參考  開啟期間重繪 {} 次、背景工作續做計時器 {} 次", paints - before.0, timers - before.1));
}

const COUNT: usize = 200;
const SUB: &str = "fe-tabs";
/// Long enough to be shortened, and different at both ends.
fn name(i: usize) -> String {
    format!("{i:03} 量測用的很長檔名-頁籤列排版與省略-ａｂｃ全形-long-name-for-measuring-{i:03}.txt")
}

pub(super) fn run(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head(&format!("{COUNT} 個頁籤"));
    let sub = dir.join(SUB);
    std::fs::create_dir(&sub).map_err(|e| e.to_string())?;
    let files: Vec<PathBuf> = (0..COUNT).map(|i| sub.join(name(i))).collect();
    let result = measure(r, &sub, &files);
    // Only what was made here: the tabs, then the files.
    let folder = sub.clone();
    call(move |a| {
        let ours = |t: &&crate::tab::Tab| t.file().is_some_and(|p| p.starts_with(&folder));
        let ids: Vec<u64> = a.tabs.iter().filter(ours).map(|t| t.id).collect();
        a.remove_tabs(&ids, a.id());
    });
    std::thread::sleep(Duration::from_millis(500));
    for f in &files {
        let _ = std::fs::remove_file(f);
    }
    let _ = std::fs::remove_dir(&sub);
    result?;
    memory::run(r, dir)?;
    session::run(r, dir)
}

fn measure(r: &mut Report, sub: &Path, files: &[PathBuf]) -> Result<(), String> {
    let text = "第一行 line one\r\n".repeat(200);
    for f in files {
        std::fs::write(f, &text).map_err(|e| e.to_string())?;
    }
    stall();
    let t = Instant::now();
    let asked = files.to_vec();
    // Past the question about so many, which nobody would answer here.
    let before = call(move |a| open_batch(a, asked));
    let folder = sub.to_owned();
    wait("開啟全部頁籤", LIMIT, move |a| {
        let ours = a.tabs.iter().filter(|t| t.buf.path.as_ref().is_some_and(|p| p.starts_with(&folder)) && t.buf.state != State::Loading);
        ours.count() == COUNT && a.frame_complete && a.stats.shown.is_some()
    })?;
    r.line(&format!("參考  一次開啟 {COUNT} 個小檔：{:.0} 毫秒", t.elapsed().as_secs_f64() * 1e3));
    opening_report(r, before);
    let m = own_usage()?;
    r.line(&format!("參考  記憶體：工作集 {:.1} MB、私有 {:.1} MB", m.working, m.private));

    // Left alone, once the threads that opened them have ended.
    std::thread::sleep(Duration::from_secs(4));
    let painted = call(|a| a.stats.paints);
    std::thread::sleep(Duration::from_secs(5));
    let (painted, threads) = (call(|a| a.stats.paints) - painted, threads());
    r.check("閒置 5 秒內的重畫次數", painted as f64, "次", 20.0);
    r.check("閒置時的執行緒數", threads as f64, "條", 40.0);

    let total = call(|a| a.tabs.len());
    r.line(&format!("參考  測試檔 {COUNT} 份，含先前已開啟的檔案共 {total} 個頁籤"));
    let last = total - 1;
    let mut ms = vec![];
    for k in 0..40usize {
        // Near and far, so that the rows have to be scrolled too.
        let i = [last, 0, last / 2, 1][k % 4] - if k % 4 == 0 { k } else { 0 };
        ms.push(timed_at(i)?);
    }
    ms.sort_by(f64::total_cmp);
    r.check("切換頁籤到畫面完成，40 次中最長", ms[ms.len() - 1], "毫秒", 50.0);
    r.line(&format!("參考  切換中位數 {:.1} 毫秒", median(ms.clone())));

    let before = call(|a| a.strip.layouts_made);
    let hwnd = call(|a| a.hwnd.0 as isize);
    stall();
    for i in 0..200 {
        input(HWND(hwnd as _), 2 * (i / 25 % 2) + 1);
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let (scrolling, _) = stall();
    r.check("捲動期間畫面最長停頓", scrolling, "毫秒", 50.0);
    type_keys(r, "200 個頁籤時", files, text.len() as u64, 0)?;
    r.fact("打字與捲動時頁籤列沒有重新排版", call(|a| a.strip.layouts_made) == before);
    // What was typed is thrown away with the tab.
    Ok(())
}

/// The threads this program has now.
fn threads() -> usize {
    let me = unsafe { GetCurrentProcessId() };
    let Ok(all) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }) else { return usize::MAX };
    let mut t = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
    let mut n = 0;
    let mut more = unsafe { Thread32First(all, &mut t) }.is_ok();
    while more {
        n += (t.th32OwnerProcessID == me) as usize;
        more = unsafe { Thread32Next(all, &mut t) }.is_ok();
    }
    let _ = unsafe { CloseHandle(all) };
    n
}

fn timed_at(i: usize) -> Result<f64, String> {
    let t = call(move |a| {
        let t = Instant::now();
        a.stats.shown = None;
        a.stats.want = Some(|a| a.tab().view.pending() == 0);
        a.activate_at(i);
        t
    });
    wait("畫面", LIMIT, |a| a.stats.shown.is_some())?;
    Ok((call(|a| a.stats.shown.unwrap()) - t).as_secs_f64() * 1e3)
}
