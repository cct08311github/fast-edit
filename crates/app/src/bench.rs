//! Built-in measurements. They drive the real window and write one text file.
use crate::app::App;
use crate::boot;
use crate::edit::{Cmd, Move};
use crate::files::{self, wide};
use crate::key_timing::{take_layouts, upper_p99, KeyFrames, KEYS};
use crate::modules;
use crate::process_usage::{own_usage, usage};
use crate::tab::State;
use crate::window::{message, pick_file, pick_folder, post};
use fastedit_core::timing::median;
use fastedit_core::Enc;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::io::AsRawHandle;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod tabs;

static RUNNING: AtomicBool = AtomicBool::new(false);
const FOLDER: &str = "FastEdit-量測暫存";
const LIMIT: Duration = Duration::from_secs(180);

struct Plan {
    dir: PathBuf,
    /// 1.0 = 2 GB main files.
    scale: f64,
    editors: Vec<(String, PathBuf, Vec<&'static str>)>,
    quit: bool,
}

fn remote(p: &Path) -> bool {
    let s = p.to_string_lossy();
    s.starts_with(r"\\") || s.get(..3).is_none_or(|root| unsafe { GetDriveTypeW(PCWSTR(wide(root).as_ptr())) } == 4)
}
fn free_space(p: &Path) -> u64 {
    let mut n = 0;
    let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide(p).as_ptr()), Some(&mut n), None, None) };
    n
}
fn known() -> Vec<(String, Option<PathBuf>, Vec<&'static str>)> {
    let roots: Vec<PathBuf> =
        ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os).map(PathBuf::from).collect();
    let find = |c: &[&str]| roots.iter().flat_map(|r| c.iter().map(move |c| r.join(c))).find(|p| p.is_file());
    vec![
        ("Notepad++".into(), find(&[r"Notepad++\notepad++.exe"]), vec!["-multiInst", "-nosession"]),
        (
            "UltraEdit".into(),
            find(&[
                r"IDM Computer Solutions\UltraEdit\uedit64.exe",
                r"UltraEdit\uedit64.exe",
                r"IDM Computer Solutions\UltraEdit\uedit32.exe",
            ]),
            vec!["/fni"],
        ),
    ]
}

fn with_unsaved() -> bool {
    crate::window::with(|a| a.unsaved()) != Some(false)
}

/// The benchmark takes over a window. Never put it in the process that
/// owns a person's tabs, even if all of them were saved when they began.
pub fn ask(h: HWND) {
    if RUNNING.load(Ordering::Relaxed) {
        return;
    }
    let child = std::env::current_exe().and_then(|exe| Command::new(exe).arg("--bench-window").spawn());
    if let Err(e) = child {
        message(h, &format!("無法建立獨立量測視窗（{e}）"), MB_ICONWARNING);
    }
}

/// Menu-driven run inside a fresh, isolated benchmark process.
pub fn choose(h: HWND) {
    if RUNNING.load(Ordering::Relaxed) {
        return;
    }
    if with_unsaved() {
        message(h, "請先存檔，再執行量測。", MB_ICONWARNING);
        return;
    }
    let t = "量測會建立測試檔、自動操作這個視窗，並把結果寫成一個文字檔，最後刪除測試檔。\n\n\
        ・選本機資料夾：需要約 8 GB 空間，並與已安裝的 Notepad++、UltraEdit 比較。\n\
        ・選伺服器資料夾：只寫入約 600 MB，不與其他軟體比較。\n\n\
        開始後請先不要使用鍵盤滑鼠，並先關閉 Notepad++ 與 UltraEdit。要繼續嗎？";
    if message(h, t, MB_YESNO | MB_ICONINFORMATION) != IDYES {
        return;
    }
    let Some(dir) = pick_folder(h) else { return };
    let far = remote(&dir);
    let scale = if far { 0.1 } else { 1.0 };
    if free_space(&dir) < (8.0e9 * scale) as u64 {
        message(h, "這個位置的空間不足，請換一個資料夾。", MB_ICONWARNING);
        return;
    }
    let mut editors = vec![];
    if !far {
        for (name, path, args) in known() {
            let path = path.or_else(|| {
                let t = format!("找不到 {name}。要自己指定它的執行檔嗎？選「否」會略過。");
                (message(h, &t, MB_YESNO | MB_ICONQUESTION) == IDYES).then(|| pick_file(h)).flatten()
            });
            if let Some(p) = path {
                editors.push((name, p, args));
            }
        }
    }
    if crate::window::with(|a| a.tabs.len() == 1 && a.tab().buf.is_blank() && a.tab().view.comp.is_none()) != Some(true) {
        message(h, "請在空白的獨立視窗重新執行量測。", MB_ICONWARNING);
        return;
    }
    start(Plan { dir, scale, editors, quit: false });
}

/// `--bench <folder> [scale]`, for automated runs.
pub fn from_args(args: &[std::ffi::OsString]) {
    let Some(dir) = args.first() else { return };
    let scale = args.get(1).and_then(|s| s.to_str()?.parse().ok()).unwrap_or(1.0f64);
    let scale = if scale.is_finite() { scale.clamp(0.01, 1.0) } else { 1.0 };
    let editors = known().into_iter().filter_map(|(n, p, a)| Some((n, p?, a))).collect();
    start(Plan { dir: dir.into(), scale, editors, quit: true });
}

fn start(p: Plan) {
    if RUNNING.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(move || {
        let dir = p.dir.join(FOLDER);
        let mut r = Report::default();
        let out = p.dir.join(format!("FastEdit-量測結果-{}.txt", std::process::id()));
        // An existing folder is left alone: only files made here are ever deleted.
        let made = std::fs::create_dir(&dir).map_err(|e| e.to_string());
        let ours = made.is_ok();
        if let Err(e) = made.and_then(|_| run(&p, &dir, &mut r)) {
            r.line(&format!("\r\n量測中斷：{e}"));
            r.bad += 1;
        }
        let folder = dir.clone();
        let safe = call(move |a| {
            let t = a.tab();
            let ours = t.file().is_some_and(|path| path.starts_with(&folder));
            if !a.unsaved() && t.view.comp.is_none() && (t.buf.is_blank() || ours) {
                a.new_file(a.id());
                true
            } else {
                false
            }
        });
        if !safe {
            r.fact("量測結束時仍有輸入或其他頁籤內容，已保留", false);
        }
        std::thread::sleep(Duration::from_millis(300));
        if ours {
            for f in FILES {
                let _ = std::fs::remove_file(dir.join(f));
            }
            let _ = std::fs::remove_dir(&dir);
        }
        // Last, so that it can be left out of a photo of the report.
        r.head("啟動時載入的模組");
        let at = boot::own();
        for l in modules::report(at[boot::At::Main as usize], at[boot::At::Frame as usize]) {
            r.line(&l);
        }
        r.text += &crate::key_timing::ending(&r.unmeasured, r.bad);
        let _ = File::create_new(&out).and_then(|mut f| f.write_all(format!("\u{FEFF}{}", r.text).as_bytes()));
        RUNNING.store(false, Ordering::Relaxed);
        let quit = p.quit;
        post(move |a| {
            if quit && safe && !a.unsaved() {
                a.quit = true;
            } else if !quit {
                a.open_file(out);
            }
        });
    });
}

#[derive(Default)]
pub struct Stats {
    /// A complete frame must also satisfy this predicate. Its second
    /// argument tells whether the caret's text row is visible.
    pub want: Option<fn(&App, bool) -> bool>,
    pub shown: Option<Instant>,
    typing: Option<KeyFrames>,
    pub stall: f32,
    pub stall_at: String,
    pub external_at: Option<Instant>,
    pub paints: u64,
    complete: u64,
    pub job_timers: u64,
}

impl Stats {
    pub(crate) fn awaiting_frame(&self) -> bool {
        self.want.is_some() || self.typing.is_some() || boot::awaiting_frame()
    }
}

struct Activity {
    paints: u64,
    unchanged: u64,
    timers: u64,
    strips: u64,
}

impl Activity {
    fn refreshes_since(&self, before: &Self) -> (u64, u64) {
        (self.paints - before.paints, self.unchanged - before.unchanged)
    }
}

fn activity(a: &App) -> Activity {
    Activity { paints: a.stats.paints, unchanged: a.unchanged_refreshes, timers: a.stats.job_timers, strips: a.strip_reuses }
}

pub fn frame(a: &mut App, now: Instant, visible: bool) {
    a.stats.complete += 1;
    if a.stats.want.is_some_and(|f| f(a, visible)) {
        a.stats.want = None;
        crate::process_usage::Submission::matched(now);
    }
    if let Some(sample) = &mut a.stats.typing {
        let t = &a.tabs[a.active];
        sample.shown((t.id, t.buf.token), t.buf.doc.revision(), now, visible);
    }
}

#[derive(Default)]
struct Report {
    text: String,
    bad: usize,
    /// Items this computer had no means to measure: neither passed nor missed.
    unmeasured: Vec<String>,
}
impl Report {
    fn line(&mut self, s: &str) {
        self.text += s;
        self.text += "\r\n";
    }
    fn head(&mut self, s: &str) {
        self.line(&format!("\r\n== {s} =="));
    }
    fn check(&mut self, name: &str, value: f64, unit: &str, limit: f64) {
        let ok = value <= limit;
        self.bad += !ok as usize;
        let shown = crate::key_timing::display_value(value, limit);
        self.line(&format!("{}  {name}：{shown} {unit}（目標 {limit} 以內）", if ok { "達標" } else { "未達" }));
    }
    fn fact(&mut self, name: &str, ok: bool) {
        self.bad += !ok as usize;
        self.line(&format!("{}  {name}", if ok { "達標" } else { "未達" }));
    }
}

fn call<R: Send + 'static>(f: impl FnOnce(&mut App) -> R + Send + 'static) -> R {
    let (tx, rx) = channel();
    post(move |a| {
        let _ = tx.send(f(a));
    });
    rx.recv().expect("window closed")
}
fn wait(what: &str, limit: Duration, mut f: impl FnMut(&mut App) -> bool + Send + Clone + 'static) -> Result<(), String> {
    let t = Instant::now();
    loop {
        let mut g = f.clone();
        if call(move |a| g(a)) {
            return Ok(());
        }
        let _ = &mut f;
        if t.elapsed() > limit {
            return Err(format!("等候「{what}」逾時"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Scrolling can deliberately leave the caret outside the viewport.
fn scrolled(a: &App, _: bool) -> bool {
    a.tab().view.pending() == 0 && !a.tab().view.rows.is_empty()
}

fn located(a: &App, visible: bool) -> bool {
    visible && a.tab().view.pending() == 0
}

/// Milliseconds from starting an action to the first complete frame that shows it.
fn timed(act: impl FnOnce(&mut App) + Send + 'static, ready: fn(&App, bool) -> bool) -> Result<f64, String> {
    measure_action(act, ready).map(|(drawing, _)| drawing)
}

/// The original action-to-frame measurement, and the same interval
/// including time in the window queue. Both use the same complete frame.
fn measure_action(act: impl FnOnce(&mut App) + Send + 'static, ready: fn(&App, bool) -> bool) -> Result<(f64, f64), String> {
    let sent = Instant::now();
    let t = call(move |a| {
        let t = Instant::now();
        a.stats.shown = None;
        a.stats.want = Some(ready);
        act(a);
        t
    });
    wait("畫面", LIMIT, |a| a.stats.shown.is_some())?;
    let s = call(|a| a.stats.shown.unwrap());
    crate::key_timing::action_ms(sent, t, s).ok_or("指令與畫面時間不符".into())
}
fn open(p: &Path) -> Result<f64, String> {
    let p = p.to_owned();
    call(|a| a.new_file(a.id()));
    timed(move |a| a.open(a.id(), p, false), |a, visible| located(a, visible) && a.tab().buf.path.is_some())
}
/// Opening without buffering makes Windows drop the file from its cache.
fn chill(p: &Path) {
    let _ = OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING.0).open(p);
}
const FILES: [&str; 10] = [
    "fe-utf8.log", "fe-big5.log", "fe-utf16.log", "fe-oneline.json", "fe-small.txt", "fe-500mb.log", "fe-attr.txt", "fe-grow.log",
    "fe-start.txt", "fe-drive.txt",
];
fn log_text() -> String {
    let mut s = String::new();
    let mut x = 88172645463325252u64;
    for i in 0..20_000 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let level = ["INFO", "INFO", "WARN", "ERROR"][(x >> 9) as usize % 4];
        s += &format!(
            "2026-12-24 {:02}:{:02}:{:02}.{:03} [{level}] 交易編號={} 處理完成 elapsed={}ms path=/api/v1/{}\r\n",
            i / 3600 % 24, i / 60 % 60, i % 60, x % 1000, x >> 30, x % 9000, x % 997
        );
    }
    s
}
fn fill(p: &Path, block: &[u8], len: f64) -> std::io::Result<()> {
    let mut f = File::create(p)?;
    let mut n = 0;
    while (n as f64) < len {
        f.write_all(block)?;
        n += block.len();
    }
    f.sync_all()
}

fn run(p: &Plan, dir: &Path, r: &mut Report) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let far = remote(&p.dir);
    machine(r);
    // Everything below is measured with whatever the window ends up drawing with.
    wait("顯示卡切換", LIMIT, |a| a.gfx.card.settled())?;
    let drawing = call(|a| match (a.gfx.on_card, a.gfx.card.log.error) {
        (true, _) => "顯示卡".to_string(),
        (false, Some(e)) => format!("軟體（未切換，錯誤 {e:#010X}）"),
        (false, None) => "軟體".to_string(),
    });
    r.line(&format!("以下量測的繪圖方式：{drawing}"));
    let ((w, h), dpi) = call(|a| (a.size, a.dpi));
    r.line(&format!("視窗客戶區：{w}×{h} 像素，縮放 {:.0}%", dpi / 96.0 * 100.0));
    r.line(&format!("測試位置：{}，檔案大小比例 {}", if far { "網路磁碟" } else { "本機磁碟" }, p.scale));

    let gb = 1073741824.0 * p.scale;
    let text = log_text();
    let f = |i: usize| dir.join(FILES[i]);
    let t = Instant::now();
    fill(&f(0), text.as_bytes(), 2.0 * gb).map_err(io)?;
    fill(&f(1), &Enc::Big5.encode(&text).unwrap(), 2.0 * gb).map_err(io)?;
    fill(&f(2), &Enc::Utf16Le.encode(&text).unwrap(), gb).map_err(io)?;
    fill(&f(3), text.replace("\r\n", ",").as_bytes(), 0.5 * gb).map_err(io)?;
    fill(&f(4), &text.as_bytes()[..text.find("[W").unwrap_or(100)], 1.0).map_err(io)?;
    r.line(&format!("建立測試檔：{:.0} 秒", t.elapsed().as_secs_f64()));

    let (cold, warm) = if far { (500.0, 500.0) } else { (300.0, 100.0) };
    for (i, name) in [(0, "UTF-8 記錄檔"), (1, "Big5 記錄檔"), (2, "UTF-16 記錄檔"), (3, "超長單行檔")] {
        let len = std::fs::metadata(f(i)).map_err(io)?.len();
        r.head(&format!("{name}，{}", crate::text::size(len)));
        let mut cold_ms = vec![];
        for _ in 0..3 {
            call(|a| a.new_file(a.id()));
            std::thread::sleep(Duration::from_millis(100));
            chill(&f(i));
            cold_ms.push(open(&f(i))?);
        }
        r.check("第一個畫面，盡量清除快取後，3 次中位數", median(cold_ms), "毫秒", cold);
        let mut warm_ms = vec![];
        for _ in 0..10 {
            warm_ms.push(open(&f(i))?);
        }
        r.check("第一個畫面，已有快取，10 次中位數", median(warm_ms), "毫秒", warm);
        jumps(r, len, far)?;
        if i < 2 {
            // The file is the block repeated whole.
            let block = if i == 0 { text.len() } else { Enc::Big5.encode(&text).unwrap().len() };
            for q in ["不存在的字串", "elapsed=8999ms"] {
                let expected = text.matches(q).count() as u64 * (len / block as u64);
                // Three runs, all shown: a single slow one on a busy machine can be told
                // from the program having become slower.
                let (mut ms, mut right) = (vec![], true);
                for _ in 0..3 {
                    let (seconds, found) = search(q)?;
                    ms.push(seconds * 1e3);
                    right &= found == Some(expected);
                }
                let each: Vec<String> = ms.iter().map(|v| format!("{v:.0}")).collect();
                let name = format!("搜尋「{q}」並數完全檔");
                r.line(&format!("參考  {name}，3 次：{} 毫秒", each.join("、")));
                r.fact(&format!("{name}，3 次筆數都是 {expected}"), right);
                let name = format!("{name}，3 次中位數");
                if far { r.line(&format!("參考  {name}：{:.0} 毫秒", median(ms))) } else { r.check(&name, median(ms), "毫秒", 1000.0) }
            }
        }
        if i == 0 {
            typing(r, f(0), len, &text)?;
            zooming(r)?;
        }
        // Last, so that taking things apart changes none of the numbers above.
        if i == 0 || i == 3 {
            breakdown(r)?;
        }
        if i == 3 {
            large(r, &f(3), len, far)?;
        }
    }
    sharing(r, dir)?;
    tabs::run(r, dir)?;
    if !far {
        attributes(r, dir)?;
        fill(&f(5), text.as_bytes(), 0.5 * gb).map_err(io)?;
        startup(r, &f(4), &f(5), &f(8));
        switching(r, &f(4), &f(9));
        cards(r, &[("超長單行檔", &f(3)), ("一般記錄檔", &f(5))], &f(9));
        compare(p, r, &f(4), &f(5));
    }
    Ok(())
}

/// Jumps to the end and to 59 other places, while line numbers are still being counted.
fn jumps(r: &mut Report, len: u64, far: bool) -> Result<(), String> {
    call(|a| a.stats.stall = 0.0);
    let ms = timed(|a| a.push(Cmd::Move(Move::DocEnd, false)), located)?;
    let t = Instant::now();
    if !call(move |a| a.tab().view.selection() == (len, len) && a.tab().buf.doc.snapshot().len() == len) {
        return Err("跳轉後的游標或檔案長度與測試檔尾不符".into());
    }
    r.check("跳到檔尾", ms, "毫秒", if far { 500.0 } else { 100.0 });
    wait("建立行號", LIMIT, |a| a.tab().buf.state != State::Loading)?;
    r.line(&format!("參考  行號全部算完：{:.0} 毫秒", t.elapsed().as_secs_f64() * 1e3));
    if let Some(([queued, started, loaded], shown)) = call(|a| a.tab().buf.source.first_tail().zip(a.stats.shown)) {
        r.line(&format!(
            "參考  檔尾首筆分頁請求：排隊 {:.1}，讀取 {:.1}，讀完至跳尾畫面 {:.1} 毫秒（可能已預讀）",
            (started - queued).as_secs_f64() * 1e3,
            (loaded - started).as_secs_f64() * 1e3,
            shown.saturating_duration_since(loaded).as_secs_f64() * 1e3
        ));
    }
    for n in 1..60u32 {
        let pos = (n * 37 % 61) as f64 / 61.0;
        timed(move |a| a.push(Cmd::ScrollTo(pos)), scrolled)?;
    }
    r.check("畫面最長停頓（跳尾、建立行號、隨機跳 59 處）", call(|a| a.stats.stall) as f64, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{}", call(|a| a.stats.stall_at.clone())));
    if len > fastedit_core::SMALL_FILE {
        r.check("記憶體", own_usage()?.working, "MB", 150.0);
        let (pages, (rows, units)) = call(|a| (a.tab().buf.source.cached_bytes(), a.tab().view.layouts()));
        let u = own_usage()?;
        r.line(&format!(
            "參考  記憶體細目：工作集 {:.1} MB，私有 {:.1} MB，尖峰工作集 {:.1} MB，頁面快取 {pages} 位元組，排版快取 {rows} 列 {units} 字",
            u.working, u.private, u.peak
        ));
    }
    Ok(())
}

/// Lets go of one thing after another and notes how much each gave back.
fn breakdown(r: &mut Report) -> Result<(), String> {
    wait("讀取頁面", LIMIT, |a| !a.tab().buf.source.reading())?;
    // One job on the UI thread, so no repaint can build anything again in between.
    let v = call(|a| -> Result<_, String> {
        let free = |drop: &mut dyn FnMut()| {
            drop();
            if let Ok(heap) = unsafe { GetProcessHeap() } {
                unsafe { HeapCompact(heap, HEAP_FLAGS(0)) };
            }
            own_usage()
        };
        Ok([
            own_usage()?,
            free(&mut || a.tab_mut().view.drop_layouts())?,
            free(&mut || a.tab().buf.source.drop_pages())?,
            free(&mut || a.gfx.release_target())?,
        ])
    })?;
    for (i, what) in ["排版快取（含整理堆積）", "頁面快取", "繪圖目標"].iter().enumerate() {
        r.line(&format!(
            "參考  清掉{what}：私有記憶體減少 {:.1} MB，工作集減少 {:.1} MB",
            v[i].private - v[i + 1].private,
            v[i].working - v[i + 1].working
        ));
    }
    r.line(&format!("參考  其餘：私有記憶體 {:.1} MB，工作集 {:.1} MB", v[3].private, v[3].working));
    // Let the window draw itself again before anything else is measured.
    std::thread::sleep(Duration::from_millis(200));
    Ok(())
}

/// The long line again, in a window as large as a 2560×1440 screen holds.
const LARGE: (u32, u32) = (2560, 1360);

fn large(r: &mut Report, file: &Path, len: u64, far: bool) -> Result<(), String> {
    r.head("超長單行檔，大視窗（2560×1360）");
    enlarged(r, |r| {
        call(|a| {
            a.new_file(a.id());
            a.tab_mut().view.drop_layouts();
        });
        open(file)?;
        jumps(r, len, far)?;
        breakdown(r)
    })
}

/// Runs `f` with the client area as large as `LARGE`, then gives the window back its size.
fn enlarged(r: &mut Report, f: impl FnOnce(&mut Report) -> Result<(), String>) -> Result<(), String> {
    let hwnd = HWND(call(|a| a.hwnd.0 as isize) as _);
    let mut was = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut was) }.map_err(|e| e.to_string())?;
    // Called from this thread, so the window handles its new size while the app is free.
    // Twice, because the menu may take another number of lines at the new width.
    for _ in 0..2 {
        let (mut outer, mut inner) = (RECT::default(), RECT::default());
        let _ = unsafe { GetWindowRect(hwnd, &mut outer) };
        let _ = unsafe { GetClientRect(hwnd, &mut inner) };
        let w = LARGE.0 as i32 + (outer.right - outer.left) - inner.right;
        let h = LARGE.1 as i32 + (outer.bottom - outer.top) - inner.bottom;
        let _ = unsafe { SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
    }
    let (w, h) = call(|a| a.size);
    r.line(&format!("參考  實際客戶區：{w}×{h} 像素"));
    r.fact("視窗已放大到指定大小", (w, h) == LARGE);
    let result = f(r);
    let (w, h) = (was.right - was.left, was.bottom - was.top);
    let _ = unsafe { SetWindowPos(hwnd, None, was.left, was.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) };
    result
}

/// One zoom step, to the frame that shows it.
fn zooming(r: &mut Report) -> Result<(), String> {
    let mut v = vec![];
    for i in 0..10 {
        let d = if i % 2 == 0 { 1.0 } else { -1.0 };
        v.push(timed(move |a| a.zoom(d), located)?);
    }
    v.sort_by(f64::total_cmp);
    r.line(&format!("參考  縮放一次到畫面更新的時間中位數：{:.1} 毫秒", v[v.len() / 2]));
    r.check("縮放一次的停頓（10 次最長）", v[v.len() - 1], "毫秒", 50.0);
    Ok(())
}

// ---- Graphics card ----------------------------------------------------------------------

/// Runs this program again to measure something in a process of its own, where the
/// graphics driver is loaded from cold, or not at all.
fn child(r: &mut Report, how: &str, file: &Path, out: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(out);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut s = spawn(Command::new(exe).arg("--bench-start").arg(out).arg(file).arg(how)).map_err(|e| e.to_string())?;
    let ended = reap(&mut s.child, LIMIT);
    let text = std::fs::read_to_string(out);
    let _ = std::fs::remove_file(out);
    if !ended {
        return Err("超過 180 秒沒有結束".into());
    }
    let text = text.map_err(|_| "沒有寫出結果")?;
    let (head, lines) = text.split_once('\n').ok_or("結果不完整")?;
    let (bad, unmeasured) = crate::key_timing::read_child_head(head).ok_or("結果不完整")?;
    r.bad += bad;
    r.unmeasured.extend(unmeasured);
    r.text += lines;
    Ok(())
}

fn switching(r: &mut Report, small: &Path, out: &Path) {
    r.head("顯示卡切換");
    r.line("另開一個行程開小檔；準備期間持續模擬打字與捲動，準備完成後停止輸入等待切換，切換後再輸入 1 秒。");
    if let Err(e) = child(r, "switch", small, out) {
        r.line(&format!("未能量測：{e}"));
        r.bad += 1;
    }
}

fn cards(r: &mut Report, files: &[(&str, &Path)], out: &Path) {
    r.head("軟體與顯示卡繪圖比較（2560×1360）");
    r.line("各另開行程；時間從送出動作到畫面完成（顯示卡是到指令送出為止，不含顯示卡實際完成的時間）。");
    for (name, file) in files {
        for (how, title) in [("draw-software", "軟體"), ("draw-hardware", "顯示卡")] {
            r.line(&format!("{name}，{title}："));
            if let Err(e) = child(r, how, file, out) {
                r.line(&format!("    未能量測：{e}"));
                r.bad += 1;
            }
        }
    }
}

/// What a run started by `child` does, on a thread beside its window.
pub fn drive(args: &[std::ffi::OsString]) {
    let Some(how) = boot::how(args).filter(|h| boot::driven(h)).map(str::to_string) else { return };
    let out = PathBuf::from(&args[1]);
    std::thread::spawn(move || {
        let mut r = Report::default();
        let done = match how.as_str() {
            "switch" => switch_run(&mut r),
            _ => draw_run(&mut r, how == "draw-hardware"),
        };
        if let Err(e) = done {
            r.line(&format!("    未能量測：{e}"));
            r.bad += 1;
        }
        let _ = std::fs::write(out, format!("{}\n{}", crate::key_timing::child_head(r.bad, &r.unmeasured), r.text));
        post(|a| a.quit = true);
    });
}

/// A key press or a wheel step, taking turns.
fn input(h: HWND, i: u32) {
    let (message, w) = match i % 4 {
        0 => (WM_CHAR, 'a' as usize),
        1 => (WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16),
        2 => (WM_CHAR, '中' as usize),
        _ => (WM_MOUSEWHEEL, 120 << 16),
    };
    let _ = unsafe { PostMessageW(Some(h), message, WPARAM(w), LPARAM(0)) };
}

/// The longest stall since the last call, and its details.
fn stall() -> (f64, String) {
    call(take_stall)
}

fn take_stall(a: &mut App) -> (f64, String) {
    (std::mem::take(&mut a.stats.stall) as f64, std::mem::take(&mut a.stats.stall_at))
}

const AFTER_SWITCH: &str = "換的那一刻到之後 1 秒，畫面最長停頓";
const SWITCHED: &str = "已換成顯示卡繪圖";

fn switch_run(r: &mut Report) -> Result<(), String> {
    wait("開檔", LIMIT, |a| a.tab().buf.path.is_some() && a.frame_complete)?;
    let hwnd = HWND(call(|a| a.hwnd.0 as isize) as _);
    let software = own_usage()?;
    stall();
    let t = Instant::now();
    let mut i = 0;
    while call(|a| a.gfx.card.under_way()) && t.elapsed() < Duration::from_secs(60) {
        input(hwnd, i);
        i += 1;
        std::thread::sleep(Duration::from_millis(15));
    }
    let (during, during_at) = stall();
    let (ready, ms, error) = call(|a| (a.gfx.card.ready() || a.gfx.on_card, a.gfx.card.log.prepared_ms, a.gfx.card.log.error));
    r.line(&format!("參考  背景準備用時：{ms:.0} 毫秒"));
    r.check("背景準備期間畫面最長停頓", during, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{during_at}"));
    if !ready {
        match error {
            Some(e) if crate::card::no_card(e) => {
                r.line(&format!("未切換：這台電腦無法建立顯示卡繪圖目標，錯誤 {e:#010X}；繼續用軟體繪圖"));
                r.unmeasured.extend([AFTER_SWITCH, SWITCHED].map(String::from));
            }
            other => {
                if let Some(e) = other {
                    r.line(&format!("參考  顯示卡背景準備的錯誤 {e:#010X}"));
                }
                r.fact("顯示卡背景準備有完成", false);
            }
        }
        return Ok(());
    }
    wait("切換", Duration::from_secs(10), |a| a.gfx.on_card)?;
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(1) {
        input(hwnd, i);
        i += 1;
        std::thread::sleep(Duration::from_millis(15));
    }
    let (after, after_at) = stall();
    let (moved, frame, still) = call(|a| {
        let log = &a.gfx.card.log;
        let moved = log.switched.zip(log.started).map_or(0.0, |(to, from)| (to - from).as_secs_f64() * 1e3);
        (moved, log.frame_ms, a.gfx.on_card)
    });
    r.line(&format!("參考  第一個完整畫面到換成顯示卡：{moved:.0} 毫秒（含模擬輸入的時間）"));
    r.line(&format!("參考  換後第一個畫面：{frame:.1} 毫秒"));
    r.check(AFTER_SWITCH, after, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{after_at}"));
    r.fact(SWITCHED, still);
    let card = own_usage()?;
    r.line(&format!(
        "參考  記憶體：換之前工作集 {:.1} MB、私有 {:.1} MB；換之後工作集 {:.1} MB、私有 {:.1} MB",
        software.working, software.private, card.working, card.private
    ));
    Ok(())
}

fn draw_run(r: &mut Report, card: bool) -> Result<(), String> {
    wait("開檔", LIMIT, |a| a.tab().buf.path.is_some() && a.tab().buf.state != State::Loading)?;
    call(|a| a.make_copy(a.id()));
    wait("本機副本", LIMIT, |a| a.tab().buf.state == State::Ready)?;
    enlarged(r, |r| {
        if card {
            call(|a| a.gfx.set_card(true));
        }
        timed(|a| a.push(Cmd::ScrollTo(0.5)), scrolled)?;
        if card && !call(|a| a.gfx.on_card) {
            return Err("顯示卡不可用（未切換），沒有數字".into());
        }
        let mut scroll = vec![];
        for _ in 0..200 {
            scroll.push(timed(|a| a.push(Cmd::Scroll(3)), scrolled)?);
        }
        // Puts the caret on screen, between two characters.
        let click = |a: &mut App| {
            if let Some(point) = a.here().hit(300, 300) {
                a.push(Cmd::Click { point, extend: false });
            }
        };
        timed(click, located)?;
        let (id, token, revision, start, len, before, rows, paints) = call(|a| {
            let t = a.tab();
            let doc = &t.buf.doc;
            let at = t.view.caret;
            if t.buf.state != State::Ready || doc.dirty() || doc.snapshot().enc != Enc::Utf8
                || t.view.selection() != (at, at) || at == 0 || at >= doc.snapshot().len()
            {
                return None;
            }
            Some((t.id, t.buf.token, doc.revision(), at, doc.snapshot().len(), a.body_reuses, a.row_repaints, a.stats.complete))
        }).ok_or("大視窗輸入前檔案或游標位置不符")?;
        let mut expected = String::new();
        let mut typing = vec![];
        let mut elapsed = vec![];
        for i in 0..200 {
            let c = ["a", "中", " ", "z"][i % 4];
            expected.push_str(c);
            let (drawing, total) = measure_action(move |a| {
                if i == 0 {
                    take_stall(a);
                    take_layouts();
                }
                a.push(Cmd::Insert(c.into(), fastedit_core::EditKind::Typing));
            }, located)?;
            typing.push(drawing);
            elapsed.push(total);
        }
        let end = start + expected.len() as u64;
        let keys = typing.len() as u64;
        let (snap, layouts, (pause, detail), kept, partial, frames) = call(move |a| {
            let t = a.tab();
            let doc = &t.buf.doc;
            if (t.id, t.buf.token) != (id, token) || doc.revision().checked_sub(revision) != Some(keys)
                || !doc.dirty() || t.view.selection() != (end, end) || t.view.pending() != 0
            {
                return None;
            }
            Some((
                doc.snapshot().clone(), take_layouts(), take_stall(a),
                a.body_reuses - before, a.row_repaints - rows, a.stats.complete - paints,
            ))
        }).ok_or("大視窗逐鍵輸入未完成")?;
        verify_typed(&snap, start, len, expected.as_bytes())?;
        if detail.is_empty() || pause <= 0.0 {
            return Err("大視窗打字期間畫面訊息計時不完整".into());
        }
        let [fresh, reused] = layouts.units;
        r.line(&format!("    200 鍵內容核對相同，長列分段排版（UTF-16 單位）：新建 {fresh}，重用 {reused}"));
        r.line(&format!("參考  {}", layouts.trim_report()));
        r.line(&format!("參考  打字全程完整畫面 {frames} 次，沿用正文次數 {kept}"));
        r.line(&format!("參考  打字局部重畫正文次數 {partial}"));
        if frames.saturating_sub(kept) < keys {
            return Err("大視窗打字重繪次數不足".into());
        }
        elapsed.sort_by(f64::total_cmp);
        r.check("大視窗送出至繪圖指令完成（200 鍵，99%）", upper_p99(&elapsed), "毫秒", 16.0);
        r.check("大視窗送出至繪圖指令完成最長時間", elapsed[elapsed.len() - 1], "毫秒", 50.0);
        r.check("大視窗打字期間單一訊息最長停頓", pause, "毫秒", 50.0);
        r.line(&format!("參考  最長停頓的細節：{detail}"));
        for (what, mut v) in [("捲動", scroll), ("打字", typing)] {
            v.sort_by(f64::total_cmp);
            r.line(&format!(
                "    {what}畫面時間：中位數 {:.1}，99% {:.1}，最長 {:.1} 毫秒",
                v[v.len() / 2],
                upper_p99(&v),
                v[v.len() - 1]
            ));
            if what == "打字" {
                r.check("大視窗打字畫面時間（200 鍵，99%）", upper_p99(&v), "毫秒", 16.0);
            }
            r.check(&format!("大視窗{what}最長停頓"), v[v.len() - 1], "毫秒", 50.0);
        }
        let u = own_usage()?;
        r.line(&format!("    記憶體：工作集 {:.1} MB，私有 {:.1} MB", u.working, u.private));
        r.check("大視窗工作集", u.working, "MB", 150.0);
        r.fact("    量測期間繪圖方式沒有改變", call(|a| a.gfx.on_card) == card);
        Ok(())
    })
}

// ---- Starting up -----------------------------------------------------------------------

/// How long a process started here may take to end.
const CHILD_LIMIT: Duration = Duration::from_secs(30);

/// Waits for a child to end; after `limit` it is killed. True if it ended by itself.
fn reap(c: &mut Child, limit: Duration) -> bool {
    // Waits on the process itself, so nothing is lost to polling.
    let ms = limit.as_millis() as u32;
    let ended = unsafe { WaitForSingleObject(HANDLE(c.as_raw_handle()), ms) } == WAIT_OBJECT_0;
    if !ended {
        let _ = c.kill();
    }
    let _ = c.wait();
    ended
}

struct Spawned {
    child: Child,
    /// The time just before the call that starts the process.
    before: u64,
    /// Milliseconds after `before`: when Windows says the process was created, and when the call returned.
    created: f64,
    returned: f64,
}
fn spawn(c: &mut Command) -> std::io::Result<Spawned> {
    let before = boot::now();
    let child = c.spawn()?;
    let after = boot::now();
    let born = boot::times(HANDLE(child.as_raw_handle())).0;
    Ok(Spawned { child, before, created: boot::since(before, born), returned: boot::since(before, after) })
}

/// For a program that only starts and ends: when the call returned and when the process ended.
fn start_and_end(c: &mut Command) -> Result<(f64, f64), String> {
    let mut s = spawn(c).map_err(|e| e.to_string())?;
    if !reap(&mut s.child, CHILD_LIMIT) {
        return Err("超過 30 秒沒有結束".into());
    }
    let ended = boot::times(HANDLE(s.child.as_raw_handle())).1;
    Ok((s.returned, boot::since(s.before, ended)))
}

/// One start of this program with a file, in milliseconds after just before the call.
struct Start {
    created: f64,
    returned: f64,
    at: [Option<f64>; boot::NAMES.len()],
    drawn_by: String,
}
impl Start {
    /// Per line of the table: when it was done, and how long it took.
    fn rows(&self) -> Vec<Option<(f64, f64)>> {
        let mut v = vec![Some((self.created, self.created)), Some((self.returned, self.returned))];
        let mut last = Some(self.created);
        for at in self.at {
            v.push(at.zip(last).map(|(t, l)| (t, t - l)));
            last = at;
        }
        v
    }
}

fn start_once(file: &Path, out: &Path, how: Option<&str>) -> Result<Start, String> {
    let _ = std::fs::remove_file(out);
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut c = Command::new(exe);
    c.arg("--bench-start").arg(out).arg(file);
    c.args(how);
    let mut s = spawn(&mut c).map_err(|e| e.to_string())?;
    let ended = reap(&mut s.child, CHILD_LIMIT);
    let text = std::fs::read_to_string(out);
    let _ = std::fs::remove_file(out);
    if !ended {
        return Err("超過 30 秒沒有結束".into());
    }
    let text = text.map_err(|_| "沒有寫出結果")?;
    let value = |name: &str| text.lines().find_map(|l| l.split_once('\t').filter(|p| p.0 == name).map(|p| p.1));
    let at = boot::NAMES.map(|name| value(name)?.parse::<f64>().ok().map(|ms| s.created + ms));
    if at[boot::At::Frame as usize].is_none() {
        return Err("結果不完整".into());
    }
    let drawn_by = value(boot::DRAWN_BY).unwrap_or("未記錄").to_string();
    Ok(Start { created: s.created, returned: s.returned, at, drawn_by })
}

/// One line per step, one column per group of starts, each the median of its group.
fn table(r: &mut Report, columns: &[(&str, &[Start])]) {
    let rows: Vec<Vec<_>> = columns.iter().map(|c| c.1.iter().map(Start::rows).collect()).collect();
    for (i, name) in ["行程建立", "建立行程的呼叫返回"].into_iter().chain(boot::NAMES).enumerate() {
        let mut line = format!("    {name}");
        for ((title, _), starts) in columns.iter().zip(&rows) {
            let v: Option<Vec<(f64, f64)>> = starts.iter().map(|s| s[i]).collect();
            line += &match v {
                Some(v) => format!(
                    "\t{title} 累計 {:.1}（本段 {:.1}）",
                    median(v.iter().map(|p| p.0).collect()),
                    median(v.iter().map(|p| p.1).collect())
                ),
                None => {
                    r.bad += 1;
                    format!("\t{title} —（未記錄）")
                }
            };
        }
        r.line(&line);
    }
}

/// Where the time goes between asking for the program and seeing the file.
fn startup(r: &mut Report, small: &Path, big: &Path, out: &Path) {
    r.head("啟動分段");
    r.line("這次量測程式本身的啟動（第一次；沒有開檔，畫面以空白文件為準），毫秒，從行程建立起算：");
    let mut last = Some(0.0);
    for (name, at) in boot::NAMES.iter().zip(boot::own()) {
        match at.zip(last) {
            Some((t, l)) => r.line(&format!("    {name}：累計 {t:.1}（本段 {:.1}）", t - l)),
            None => r.fact(&format!("啟動分段「{name}」有記錄"), false),
        }
        last = at;
    }
    r.line(&format!("    第一個畫面的繪圖方式：{}", boot::renderer()));
    r.line("以下以呼叫 CreateProcess 之前為 0 毫秒（行程建立時間的解析度較粗，差值可能略為負數）。");
    if let Err(e) = started(r, small, big, out) {
        r.line(&format!("未能量測：{e}"));
        r.bad += 1;
    }
}

fn started(r: &mut Report, small: &Path, big: &Path, out: &Path) -> Result<(), String> {
    let many = |file: &Path, n: usize| (0..n).map(|_| start_once(file, out, None)).collect::<Result<Vec<_>, _>>();
    let starts = many(small, 6)?;
    r.line("開小檔啟動 6 次：");
    table(r, &[("第 1 次", &starts[..1]), ("後續中位數", &starts[1..])]);

    let size = crate::text::size(std::fs::metadata(big).map_or(0, |m| m.len()));
    let ms = median(many(big, 3)?.iter().filter_map(|s| s.at[boot::At::Frame as usize]).collect());
    r.line(&format!("開 {size} 檔：呼叫到第一個完整畫面 {ms:.0} 毫秒（3 次中位數）"));

    // Controls, taken in turns so that none profits from running later.
    let (mut windows, mut empty, mut usual, mut hardware, mut software) = (vec![], vec![], vec![], vec![], vec![]);
    let own = std::env::current_exe().map_err(|e| e.to_string())?;
    for _ in 0..3 {
        let mut cmd = Command::new(system().join("cmd.exe"));
        windows.push(start_and_end(cmd.args(["/c", "exit"]).creation_flags(CREATE_NO_WINDOW.0))?);
        empty.push(start_and_end(Command::new(&own).arg("--bench-exit"))?);
        usual.push(start_once(small, out, None)?);
        hardware.push(start_once(small, out, Some("hardware"))?);
        software.push(start_once(small, out, Some("software"))?);
    }
    r.line("對照：只啟動就結束（3 次中位數）：");
    for (name, v) in [("Windows 內建 cmd.exe /c exit", windows), ("本量測程式，進入 main 就結束", empty)] {
        r.line(&format!(
            "    {name}：呼叫前到返回 {:.1} 毫秒，到行程結束 {:.1} 毫秒",
            median(v.iter().map(|p| p.0).collect()),
            median(v.iter().map(|p| p.1).collect())
        ));
    }
    r.line("對照：預設（先軟體再換）、硬體（原做法）與只用軟體，開小檔（交錯各 3 次，取中位數）：");
    r.line(&format!(
        "    第一個畫面的繪圖方式：預設 {}，硬體 {}，軟體 {}",
        usual[0].drawn_by, hardware[0].drawn_by, software[0].drawn_by
    ));
    table(r, &[("預設", &usual), ("硬體", &hardware), ("軟體", &software)]);
    Ok(())
}

/// Seconds, and the number found: `None` if the search did not finish.
fn search(q: &str) -> Result<(f64, Option<u64>), String> {
    let q = q.to_string();
    let t = Instant::now();
    let snap = call(|a| a.tab().buf.doc.snapshot().clone());
    let query = fastedit_core::search::Query::new(&q, snap.enc, true).map_err(|c| c.to_string())?;
    let found = query.count(&snap, files::threads(), &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    Ok((t.elapsed().as_secs_f64(), found))
}

fn typing(r: &mut Report, file: PathBuf, len: u64, block: &str) -> Result<(), String> {
    let (line, start) = crate::key_timing::middle(block, len).ok_or("測試記錄檔長度不符")?;
    let before = call(|a| {
        take_stall(a);
        crate::window::trace::take_labels();
        activity(a)
    });
    let t = Instant::now();
    call(|a| a.make_copy(a.id()));
    wait("本機副本", LIMIT, |a| matches!(a.tab().buf.state, State::Ready))?;
    r.line(&format!("參考  建立可編輯的本機副本：{:.1} 秒", t.elapsed().as_secs_f64()));
    // Include the switch to the editable copy. Never accept a frame from
    // before the jump, or reset an unreported stall before the first key.
    let ms = timed(move |a| a.push(Cmd::GotoLine(line)), located)?;
    let ((pause, detail), after, [made, reused, direct]) =
        call(|a| (take_stall(a), activity(a), crate::window::trace::take_labels()));
    let (paints, unchanged) = after.refreshes_since(&before);
    r.line(&format!("參考  建立本機副本至跳到中段的繪製次數：{}", paints - unchanged));
    r.line(&format!("參考  同期畫面更新要求 {paints} 次、畫面相同免送出 {unchanged} 次"));
    r.line(&format!("參考  同期沿用完整頁籤列的次數：{}", after.strips - before.strips));
    r.line(&format!("參考  同期介面文字排版：新建 {made} 次，重用 {reused} 次，直接繪製 {direct} 次"));
    r.check("建立本機副本至跳到中段的畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    r.line(&format!("參考  跳到檔案中段至畫面完成：{ms:.1} 毫秒"));
    type_keys(r, "檔案中段", &[file], len, start)
}

/// A thousand edits to a fresh, generated document. Verify the bytes as
/// well as the revision count before using the timing samples.
fn type_keys(r: &mut Report, place: &str, targets: &[PathBuf], len: u64, start: u64) -> Result<(), String> {
    let targets = targets.iter().map(|p| files::disk_path(p)).collect::<std::io::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    let hwnd = call(move |a| {
        let t = a.tab();
        let doc = &t.buf.doc;
        let snap = doc.snapshot();
        if !t.buf.path.as_ref().is_some_and(|p| targets.contains(p)) || t.buf.state != State::Ready
            || doc.dirty() || snap.len() != len || snap.enc != Enc::Utf8 || snap.cr_only() || !t.buf.crlf
            || t.view.pending() != 0 || t.view.comp.is_some() || t.view.selection() != (start, start)
        {
            return None;
        }
        a.stats.typing = Some(KeyFrames::new((t.id, t.buf.token), doc.revision()));
        Some(a.hwnd.0 as isize)
    }).ok_or("輸入前的檔案、編碼或游標位置與測試資料不符")?;
    let mut expected = String::new();
    let mut sent = Vec::with_capacity(KEYS);
    for i in 0..KEYS {
        let c = if i % 50 == 49 { '\r' } else { ['a', '中', ' ', 'z'][i % 4] };
        if c == '\r' {
            expected.push_str("\r\n");
        } else {
            expected.push(c);
        }
        sent.push(Instant::now());
        // SAFETY: the benchmark's own window, with a single UTF-16 unit and no pointer.
        let result = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_CHAR, WPARAM(c as usize), LPARAM(0)) };
        if let Err(e) = result {
            call(|a| a.stats.typing = None);
            return Err(format!("無法送出測試按鍵（{e}）"));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let (sample, id, revision, typed, snap, (pause, detail)) = call(|a| {
        let sample = a.stats.typing.take();
        let t = a.tab();
        let doc = &t.buf.doc;
        (sample, (t.id, t.buf.token), doc.revision(), doc.dirty(), doc.snapshot().clone(), take_stall(a))
    });
    let Some((mut keys, mut frames)) = sample.and_then(|s| s.elapsed(&sent, id, revision)) else {
        return Err("未能核對每次按鍵和顯示畫面".into());
    };
    verify_typed(&snap, start, len, expected.as_bytes())?;
    if !typed || frames.len() < 100 {
        return Err("輸入測試未完成或內容不符".into());
    }
    keys.sort_by(f64::total_cmp);
    frames.sort_by(f64::total_cmp);
    r.check(&format!("{place}輸入 1,000 鍵，99% 的反應時間（{} 個畫面）", frames.len()), upper_p99(&frames), "毫秒", 16.0);
    r.check(&format!("{place}逐鍵反應時間（送出至繪圖指令完成，1,000 鍵，99%）"), upper_p99(&keys), "毫秒", 16.0);
    r.check(&format!("{place}逐鍵最長停頓（送出至繪圖指令完成）"), keys[keys.len() - 1], "毫秒", 50.0);
    r.line(&format!("參考  逐鍵反應時間中位數 {:.1} 毫秒", keys[keys.len() / 2]));
    r.check("輸入期間畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    Ok(())
}

fn verify_typed(snap: &fastedit_core::Snapshot, start: u64, len: u64, bytes: &[u8]) -> Result<(), String> {
    let mut actual = Vec::new();
    snap.read_into(start, start + bytes.len() as u64, &mut actual).map_err(|e| e.to_string())?;
    if snap.enc != Enc::Utf8 || snap.len() != len + bytes.len() as u64 || actual != bytes {
        return Err("輸入測試未完成或內容不符".into());
    }
    Ok(())
}

/// Another program must be able to keep writing, and we must notice.
fn sharing(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head("與其他程式共用檔案");
    let p = dir.join(FILES[7]);
    std::fs::write(&p, "第一行\r\n".repeat(1000)).map_err(|e| e.to_string())?;
    open(&p)?;
    wait("載入", LIMIT, |a| a.tab().buf.state != State::Loading)?;
    std::thread::sleep(Duration::from_millis(1100));
    let step = |name: &str, f: &dyn Fn() -> std::io::Result<()>, r: &mut Report| {
        call(|a| a.stats.external_at = None);
        let t = Instant::now();
        r.fact(&format!("開著檔案時，其他程式可以{name}"), f().is_ok());
        let seen = wait("偵測", Duration::from_secs(5), |a| a.stats.external_at.is_some()).is_ok();
        let secs = if seen { (call(|a| a.stats.external_at.unwrap()) - t).as_secs_f64() } else { 99.0 };
        r.check(&format!("偵測到{name}"), secs, "秒", 2.0);
    };
    step("新增內容", &|| OpenOptions::new().append(true).open(&p)?.write_all(b"x\r\n"), r);
    step("截短", &|| OpenOptions::new().write(true).open(&p)?.set_len(10), r);
    let away = p.with_extension("old");
    step("輪替", &|| {
        std::fs::rename(&p, &away)?;
        std::fs::write(&p, b"new\r\n")
    }, r);
    let _ = std::fs::remove_file(&away);
    Ok(())
}

fn system() -> PathBuf {
    let mut b = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(Some(&mut b)) } as usize;
    PathBuf::from(String::from_utf16_lossy(&b[..n]))
}
fn attributes(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head("存檔");
    let e = |e: std::io::Error| e.to_string();
    let p = dir.join(FILES[6]);
    std::fs::write(&p, "原始內容\r\n").map_err(e)?;
    // A permission of its own, so a save that lost it would show.
    let granted = Command::new(system().join("icacls.exe")).arg(&p).args(["/grant", "*S-1-1-0:R"]).creation_flags(CREATE_NO_WINDOW.0).output();
    std::thread::sleep(Duration::from_millis(50));
    let look = |p: &Path| std::fs::metadata(p).map(|m| (m.creation_time(), m.file_attributes())).map_err(e);
    let (before, acl) = (look(&p)?, files::access_list(&p).ok());
    let own = granted.is_ok_and(|o| o.status.success()) && acl.as_deref().is_some_and(crate::key_timing::own_grant);
    r.fact("測試檔已有自己的存取權限", own);
    open(&p)?;
    wait("載入", LIMIT, |a| a.tab().buf.state == State::Ready)?;
    call(|a| {
        a.push(Cmd::Insert("新增 ".into(), fastedit_core::EditKind::Single));
        a.save(a.id(), None, false);
    });
    wait("存檔", LIMIT, |a| !a.tab().buf.doc.dirty())?;
    r.fact("內容正確", std::fs::read(&p).map_err(e)? == "新增 原始內容\r\n".as_bytes());
    r.fact("建立時間與屬性不變", look(&p)? == before);
    r.fact("存取權限不變", own && files::access_list(&p).ok() == acl);
    let left = std::fs::read_dir(dir).map_err(e)?.flatten().any(|f| f.file_name().to_string_lossy().starts_with('~'));
    r.fact("沒有留下暫存檔", !left);
    Ok(())
}

// ---- Other editors ---------------------------------------------------------------------

/// Finds a visible window of process `pid` whose title contains `name`.
fn window_of(pid: u32, name: &str) -> Option<HWND> {
    struct Want<'a>(u32, &'a str, Option<HWND>);
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let w = unsafe { &mut *(l.0 as *mut Want) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == w.0 && unsafe { IsWindowVisible(h) }.as_bool() {
            let mut b = [0u16; 512];
            let n = unsafe { InternalGetWindowText(h, &mut b) } as usize;
            if String::from_utf16_lossy(&b[..n]).contains(w.1) {
                w.2 = Some(h);
            }
        }
        true.into()
    }
    let mut w = Want(pid, name, None);
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut w as *mut _ as isize)) };
    w.2
}
struct Launch {
    ms: f64,
    mb: f64,
    /// As in `Spawned`.
    created: f64,
    returned: f64,
}
/// Starts an editor with a file and waits until its window names the file and answers messages.
fn launch(exe: &Path, args: &[&str], file: &Path) -> Result<Launch, String> {
    let t = Instant::now();
    let mut command = Command::new(exe);
    command.args(args).arg(file);
    let Spawned { child: mut c, created, returned, .. } = spawn(&mut command).map_err(|e| e.to_string())?;
    let name = file.file_name().unwrap().to_string_lossy().into_owned();
    let result = loop {
        if t.elapsed() > LIMIT {
            break Err("超過 180 秒".to_string());
        }
        if let Ok(Some(_)) = c.try_wait() {
            return Err("程式交給另一個已開啟的視窗，請先關閉後重測".into());
        }
        if let Some(h) = window_of(c.id(), &name) {
            let ok = unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, 1000, None) };
            if ok.0 != 0 {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                std::thread::sleep(Duration::from_millis(1500));
                let used = usage(HANDLE(c.as_raw_handle()));
                let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                break used.map(|u| Launch { ms, mb: u.working, created, returned });
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    reap(&mut c, Duration::from_secs(10));
    result
}
fn version(p: &Path) -> String {
    unsafe {
        let w = wide(p);
        let n = GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None);
        let mut b = vec![0u8; n as usize];
        let (mut v, mut len) = (std::ptr::null_mut(), 0);
        if n == 0
            || GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, n, b.as_mut_ptr() as _).is_err()
            || !VerQueryValueW(b.as_ptr() as _, windows::core::w!("\\"), &mut v, &mut len).as_bool()
            || (len as usize) < size_of::<VS_FIXEDFILEINFO>()
        {
            return "版本不明".into();
        }
        let i = &*(v as *const VS_FIXEDFILEINFO);
        let (m, l) = (i.dwFileVersionMS, i.dwFileVersionLS);
        format!("{}.{}.{}.{}", m >> 16, m & 0xFFFF, l >> 16, l & 0xFFFF)
    }
}
fn compare(p: &Plan, r: &mut Report, small: &Path, big: &Path) {
    r.head("與其他編輯器比較");
    r.line("量法相同：從啟動程式，到視窗標題出現檔名且能回應為止；各 3 次取中位數。");
    r.line("但那一刻各程式載入的範圍不同（FastEdit 先顯示第一頁，其餘在背景讀），數字只供參考。");
    let size = std::fs::metadata(big).map_or(0, |m| m.len());
    let mut editors = vec![("FastEdit".to_string(), std::env::current_exe().unwrap_or_default(), vec![])];
    editors.extend(p.editors.iter().cloned());
    for (name, exe, args) in editors {
        let v = if name == "FastEdit" { env!("CARGO_PKG_VERSION").into() } else { version(&exe) };
        r.line(&format!("{name} {v}"));
        for (what, file) in [("小檔案".to_string(), small), (crate::text::size(size), big)] {
            let mut all = vec![];
            for _ in 0..3 {
                match launch(&exe, &args, file) {
                    Ok(l) => all.push(l),
                    Err(e) => {
                        r.line(&format!("    {what}：未能量測，{e}"));
                        break;
                    }
                }
            }
            if let [_, _, last] = &all[..] {
                let mid = |f: fn(&Launch) -> f64| median(all.iter().map(f).collect());
                let ms = mid(|l| l.ms);
                r.line(&format!("    {what}：{ms:.0} 毫秒，記憶體 {:.0} MB", last.mb));
                r.line(&format!(
                    "    {what}分段：呼叫前到行程建立 {:.1} 毫秒，到呼叫返回 {:.1} 毫秒，總時間 {ms:.0} 毫秒",
                    mid(|l| l.created),
                    mid(|l| l.returned)
                ));
            }
        }
    }
    if p.editors.is_empty() {
        r.line("（沒有找到 Notepad++ 或 UltraEdit）");
    }
}

fn machine(r: &mut Report) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let _ = unsafe { GlobalMemoryStatusEx(&mut m) };
    r.line(&format!("FastEdit {} 量測結果", env!("CARGO_PKG_VERSION")));
    r.line(&format!(
        "電腦：{}，{} 執行緒，記憶體 {:.0} GB",
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        m.ullTotalPhys as f64 / 1073741824.0
    ));
    r.line("「畫面」的時間都算到繪圖指令完成為止，不含桌面合成與螢幕更新。");
}
