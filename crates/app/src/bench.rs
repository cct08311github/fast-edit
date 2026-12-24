//! Built-in measurements. They drive the real window and write one text file.
use crate::app::{App, Cmd, Move, State};
use crate::files::{self, wide};
use crate::window::{message, pick_file, pick_folder, post};
use fastedit_core::Enc;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::ProcessStatus::*;
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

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
    s.starts_with(r"\\") || unsafe { GetDriveTypeW(PCWSTR(wide(&s[..s.len().min(3)]).as_ptr())) } == 4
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

fn with_dirty() -> bool {
    crate::window::with(|a| a.doc.dirty()) != Some(false)
}

/// Menu entry: explains, asks where, and starts.
pub fn ask(h: HWND) {
    if RUNNING.load(Ordering::Relaxed) {
        return;
    }
    if with_dirty() {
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
                (message(h, &t, MB_YESNO | MB_ICONQUESTION) == IDYES).then(|| pick_file(h, false)).flatten()
            });
            if let Some(p) = path {
                editors.push((name, p, args));
            }
        }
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
        let mut r = Report { text: String::new(), bad: 0 };
        let out = p.dir.join(format!("FastEdit-量測結果-{}.txt", std::process::id()));
        // An existing folder is left alone: only files made here are ever deleted.
        let made = std::fs::create_dir(&dir).map_err(|e| e.to_string());
        let ours = made.is_ok();
        if let Err(e) = made.and_then(|_| run(&p, &dir, &mut r)) {
            r.line(&format!("\r\n量測中斷：{e}"));
            r.bad += 1;
        }
        call(|a| a.new_file());
        std::thread::sleep(Duration::from_millis(300));
        if ours {
            for f in FILES {
                let _ = std::fs::remove_file(dir.join(f));
            }
            let _ = std::fs::remove_dir(&dir);
        }
        r.line(&format!("\r\n未達標或未完成的項目：{}", r.bad));
        let _ = File::create_new(&out).and_then(|mut f| f.write_all(format!("\u{FEFF}{}", r.text).as_bytes()));
        RUNNING.store(false, Ordering::Relaxed);
        let quit = p.quit;
        post(move |a| if quit { a.quit = true } else { a.open(out, false) });
    });
}

struct Report {
    text: String,
    bad: usize,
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
        self.line(&format!("{}  {name}：{value:.1} {unit}（目標 {limit} 以內）", if ok { "達標" } else { "未達" }));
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
/// Milliseconds from starting an action to the first complete frame that shows it.
fn timed(act: impl FnOnce(&mut App) + Send + 'static, ready: fn(&App) -> bool) -> Result<f64, String> {
    let t = call(move |a| {
        let t = Instant::now();
        a.stats.shown = None;
        a.stats.want = Some(ready);
        act(a);
        t
    });
    wait("畫面", LIMIT, |a| a.stats.shown.is_some())?;
    let s = call(|a| a.stats.shown.unwrap());
    Ok((s - t).as_secs_f64() * 1e3)
}
fn open(p: &Path) -> Result<f64, String> {
    let p = p.to_owned();
    call(|a| a.new_file());
    timed(move |a| a.open(p, false), |a| a.path.is_some() && a.pending() == 0)
}
fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}
/// Opening without buffering makes Windows drop the file from its cache.
fn chill(p: &Path) {
    let _ = OpenOptions::new().read(true).custom_flags(FILE_FLAG_NO_BUFFERING.0).open(p);
}
fn memory(h: HANDLE) -> f64 {
    let mut m = PROCESS_MEMORY_COUNTERS::default();
    let _ = unsafe { GetProcessMemoryInfo(h, &mut m, size_of::<PROCESS_MEMORY_COUNTERS>() as u32) };
    m.WorkingSetSize as f64 / 1048576.0
}

const FILES: [&str; 8] = [
    "fe-utf8.log", "fe-big5.log", "fe-utf16.log", "fe-oneline.json", "fe-small.txt", "fe-500mb.log", "fe-attr.txt", "fe-grow.log",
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
        r.head(&format!("{name}，{}", crate::app::size(len)));
        let mut cold_ms = vec![];
        for _ in 0..3 {
            call(|a| a.new_file());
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
        call(|a| a.stats.stall = 0.0);
        let ms = timed(|a| a.push(Cmd::Move(Move::DocEnd, false)), |a| a.pending() == 0)?;
        r.check("跳到檔尾", ms, "毫秒", if far { 500.0 } else { 100.0 });
        let t = Instant::now();
        wait("建立行號", LIMIT, |a| a.state != State::Loading)?;
        r.line(&format!("參考  行號全部算完：{:.0} 毫秒", t.elapsed().as_secs_f64() * 1e3));
        for n in 1..60u32 {
            let pos = (n * 37 % 61) as f64 / 61.0;
            timed(move |a| a.push(Cmd::ScrollTo(pos)), |a| a.pending() == 0)?;
        }
        r.check("畫面最長停頓（跳尾、建立行號、隨機跳 59 處）", call(|a| a.stats.stall) as f64, "毫秒", 50.0);
        r.line(&format!("參考  最長停頓的細節：{}", call(|a| a.stats.stall_at.clone())));
        if len > fastedit_core::SMALL_FILE {
            r.check("記憶體", memory(unsafe { GetCurrentProcess() }), "MB", 150.0);
        }
        if i < 2 {
            for q in ["不存在的字串", "elapsed=8999ms"] {
                let secs = search(q)?;
                let name = format!("搜尋「{q}」並數完全檔");
                if far { r.line(&format!("參考  {name}：{:.0} 毫秒", secs * 1e3)) } else { r.check(&name, secs * 1e3, "毫秒", 1000.0) }
            }
        }
        if i == 0 {
            typing(r)?;
        }
    }
    sharing(r, dir)?;
    if !far {
        attributes(r, dir)?;
        fill(&f(5), text.as_bytes(), 0.5 * gb).map_err(io)?;
        compare(p, r, &f(4), &f(5));
    }
    Ok(())
}

fn search(q: &str) -> Result<f64, String> {
    let q = q.to_string();
    let t = Instant::now();
    let snap = call(|a| a.doc.snapshot().clone());
    let query = fastedit_core::search::Query::new(&q, snap.enc, true).map_err(|c| c.to_string())?;
    query.count(&snap, files::threads(), &AtomicBool::new(false)).map_err(|e| e.to_string())?;
    Ok(t.elapsed().as_secs_f64())
}

fn typing(r: &mut Report) -> Result<(), String> {
    let t = Instant::now();
    call(|a| a.make_copy());
    wait("本機副本", LIMIT, |a| matches!(a.state, State::Ready))?;
    r.line(&format!("參考  建立可編輯的本機副本：{:.1} 秒", t.elapsed().as_secs_f64()));
    let hwnd = call(|a| {
        let n = a.doc.snapshot().newlines().unwrap_or(0) / 2;
        a.push(Cmd::GotoLine(n));
        a.stats.latencies.clear();
        a.hwnd.0 as isize
    });
    wait("跳到中間", LIMIT, |a| a.pending() == 0 && a.stats.complete)?;
    call(|a| {
        a.stats.latencies.clear();
        a.stats.stall = 0.0;
    });
    for i in 0..1000u32 {
        let c = if i % 50 == 49 { 13 } else { ['a', '中', ' ', 'z'][i as usize % 4] as usize };
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_CHAR, WPARAM(c), LPARAM(0)) };
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let (mut v, typed, stall) = call(|a| (std::mem::take(&mut a.stats.latencies), a.doc.dirty(), a.stats.stall));
    v.sort_by(f32::total_cmp);
    if !typed || v.len() < 100 {
        return Err("輸入測試沒有完成".into());
    }
    r.check(&format!("檔案中段輸入 1,000 鍵，99% 的反應時間（{} 個畫面）", v.len()), v[v.len() * 99 / 100] as f64, "毫秒", 16.0);
    r.line(&format!("參考  反應時間中位數 {:.1}，最長 {:.1} 毫秒", v[v.len() / 2], v[v.len() - 1]));
    r.check("輸入期間畫面最長停頓", stall as f64, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{}", call(|a| a.stats.stall_at.clone())));
    Ok(())
}

/// Another program must be able to keep writing, and we must notice.
fn sharing(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head("與其他程式共用檔案");
    let p = dir.join(FILES[7]);
    std::fs::write(&p, "第一行\r\n".repeat(1000)).map_err(|e| e.to_string())?;
    open(&p)?;
    wait("載入", LIMIT, |a| a.state != State::Loading)?;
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
    let _ = Command::new(system().join("icacls.exe")).arg(&p).args(["/grant", "*S-1-1-0:R"]).creation_flags(CREATE_NO_WINDOW.0).output();
    std::thread::sleep(Duration::from_millis(50));
    let look = |p: &Path| std::fs::metadata(p).map(|m| (m.creation_time(), m.file_attributes())).map_err(e);
    let (before, acl) = (look(&p)?, files::access_list(&p).ok());
    open(&p)?;
    wait("載入", LIMIT, |a| a.state == State::Ready)?;
    call(|a| {
        a.push(Cmd::Insert("新增 ".into(), fastedit_core::EditKind::Single));
        a.save(None, false, false);
    });
    wait("存檔", LIMIT, |a| !a.doc.dirty())?;
    r.fact("內容正確", std::fs::read(&p).map_err(e)? == "新增 原始內容\r\n".as_bytes());
    r.fact("建立時間與屬性不變", look(&p)? == before);
    r.fact("存取權限不變", files::access_list(&p).ok() == acl && acl.is_some());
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
/// Starts an editor with a file and waits until its window names the file and answers messages.
fn launch(exe: &Path, args: &[&str], file: &Path) -> Result<(f64, f64), String> {
    let t = Instant::now();
    let mut c = Command::new(exe).args(args).arg(file).spawn().map_err(|e| e.to_string())?;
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
                use std::os::windows::io::AsRawHandle;
                let mb = memory(HANDLE(c.as_raw_handle()));
                let _ = unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) };
                break Ok((ms, mb));
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    };
    let t = Instant::now();
    while c.try_wait().ok().flatten().is_none() {
        if t.elapsed() > Duration::from_secs(10) {
            let _ = c.kill();
            let _ = c.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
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
    let size = std::fs::metadata(big).map_or(0, |m| m.len());
    let mut all = vec![("FastEdit".to_string(), std::env::current_exe().unwrap_or_default(), vec![])];
    all.extend(p.editors.iter().cloned());
    for (name, exe, args) in all {
        let v = if name == "FastEdit" { env!("CARGO_PKG_VERSION").into() } else { version(&exe) };
        r.line(&format!("{name} {v}"));
        for (what, file) in [("小檔案".to_string(), small), (crate::app::size(size), big)] {
            let mut ms = vec![];
            let mut mb = 0.0;
            for _ in 0..3 {
                match launch(&exe, &args, file) {
                    Ok((t, m)) => {
                        ms.push(t);
                        mb = m;
                    }
                    Err(e) => {
                        r.line(&format!("    {what}：未能量測，{e}"));
                        break;
                    }
                }
            }
            if ms.len() == 3 {
                r.line(&format!("    {what}：{:.0} 毫秒，記憶體 {mb:.0} MB", median(ms)));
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
}
