//! Built-in measurements. They drive the real window and write one text file.
use crate::app::App;
use crate::boot;
use crate::edit::{Cmd, Move};
use crate::files::{self, wide};
use crate::key_timing::{key_details, take_layouts, upper_p99, DrawKey, KeyFrames, KEYS};
use crate::modules;
use crate::process_usage::{own_usage, usage};
use crate::tab::State;
use crate::window::{message, pick_file, pick_folder, post};
use fastedit_core::timing::median;
use fastedit_core::Enc;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::io::AsRawHandle;
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Memory::{GetProcessHeap, HeapCompact, HEAP_FLAGS};
use windows::Win32::System::SystemInformation::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::WindowsAndMessaging::*;

mod tabs;

const IDLE: u8 = 0;
const RUNNING: u8 = 1;
const CLOSING: u8 = 2;
static CONTROL: Control = Control::new();
static FAILED: AtomicBool = AtomicBool::new(false);

pub(crate) fn automation_failed() -> bool {
    FAILED.load(Ordering::Acquire)
}

pub(crate) fn automation_error(message: &str) {
    FAILED.store(true, Ordering::Release);
    let _ = writeln!(io::stderr(), "{message}");
}

fn automated_output<T>(failed: &AtomicBool, result: io::Result<T>) -> io::Result<T> {
    if let Err(e) = &result {
        failed.store(true, Ordering::Release);
        let _ = writeln!(io::stderr(), "無法寫入量測報告（{e}）");
    }
    result
}

/// Leave the window and its job queue alive while the worker clears its files.
/// The UI thread alone starts a run, requests closure and resumes normal quit.
struct Control {
    state: AtomicU8,
    cancel_search: AtomicBool,
}
struct Run<'a>(&'a Control);

impl Control {
    const fn new() -> Self {
        Self { state: AtomicU8::new(IDLE), cancel_search: AtomicBool::new(false) }
    }

    fn begin(&self) -> Option<Run<'_>> {
        self.state.compare_exchange(IDLE, RUNNING, Ordering::AcqRel, Ordering::Acquire).ok()?;
        // Only the UI thread can start or close a run. Never reset a live search.
        self.cancel_search.store(false, Ordering::Release);
        Some(Run(self))
    }

    fn defer_close(&self) -> bool {
        if self.state.compare_exchange(RUNNING, CLOSING, Ordering::AcqRel, Ordering::Acquire) == Err(IDLE) {
            return false;
        }
        self.cancel_search.store(true, Ordering::Release);
        true
    }

    fn cancelled(&self) -> bool {
        self.state.load(Ordering::Acquire) == CLOSING
    }

    fn continuing(&self) -> Result<(), String> {
        if self.cancelled() { Err("已要求關閉量測視窗".into()) } else { Ok(()) }
    }
}

impl Drop for Run<'_> {
    fn drop(&mut self) {
        self.0.state.store(IDLE, Ordering::Release);
    }
}

pub(crate) fn defer_close() -> bool {
    CONTROL.defer_close()
}

fn continuing() -> Result<(), String> {
    CONTROL.continuing()
}
const FOLDER: &str = "FastEdit-量測暫存";
const LIMIT: Duration = Duration::from_secs(180);

struct Plan {
    dir: PathBuf,
    /// 1.0 = 2 GB main files.
    scale: f64,
    editors: Vec<(String, PathBuf, Vec<&'static str>)>,
    quit: bool,
}

fn drive_letter(p: &Path) -> Option<u8> {
    use std::path::{Component, Prefix};
    let path = files::disk_path(p).ok()?;
    let Component::Prefix(prefix) = path.components().next()? else { return None };
    match prefix.kind() {
        Prefix::Disk(letter) | Prefix::VerbatimDisk(letter) => Some(letter),
        _ => None,
    }
}

fn remote(p: &Path) -> bool {
    let Some(letter) = drive_letter(p) else { return true };
    let root = [letter as u16, b':' as u16, b'\\' as u16, 0];
    // A drive we cannot identify gets only the smaller set of measurements.
    matches!(unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) }, 0 | 1 | 4)
}
fn free_space(p: &Path) -> u64 {
    let mut n = 0;
    let _ = unsafe { GetDiskFreeSpaceExW(PCWSTR(wide(p).as_ptr()), Some(&mut n), None, None) };
    n
}

fn enough_space(free: u64, scale: f64, far: bool) -> bool {
    // Local runs have a fixed 100 x 3 MiB batch even at the smallest scale.
    // At full scale a private edit copy can coexist with 5.5 GiB of files.
    let gib = 1_073_741_824.0 * scale;
    let batch = if far { 0.0 } else { 6.0 * gib + (320 << 20) as f64 };
    free >= (8.0 * gib).max(batch).ceil() as u64
}

fn scale_for(far: bool, args: &[std::ffi::OsString]) -> Result<f64, &'static str> {
    let maximum = if far { 0.1 } else { 1.0 };
    match args {
        [] => Ok(maximum),
        [s] => s.to_str().and_then(|s| s.parse().ok()).filter(|x| (0.01..=maximum).contains(x))
            .ok_or(if far { "網路量測比例須介於 0.01 與 0.1" } else { "本機量測比例須介於 0.01 與 1" }),
        _ => Err("量測只接受資料夾和一個比例"),
    }
}
fn known() -> Vec<(String, Option<PathBuf>, Vec<&'static str>)> {
    let roots: Vec<PathBuf> =
        ["ProgramFiles", "ProgramFiles(x86)"].iter().filter_map(std::env::var_os)
            .map(PathBuf::from).filter(|p| p.is_absolute() && drive_letter(p).is_some()).collect();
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
    if CONTROL.state.load(Ordering::Acquire) != IDLE {
        return;
    }
    let child = std::env::current_exe().and_then(|exe| Command::new(exe).arg("--bench-window").spawn());
    if let Err(e) = child {
        message(h, &format!("無法建立獨立量測視窗（{e}）"), MB_ICONWARNING);
    }
}

// Both entry points must compare the exact disk spelling used by open_scoped.
fn measurement_folder(path: &Path) -> Result<PathBuf, &'static str> {
    files::disk_path(path).map_err(|_| "無法辨識量測資料夾")
}

/// Menu-driven run inside a fresh, isolated benchmark process.
pub fn choose(h: HWND) {
    if CONTROL.state.load(Ordering::Acquire) != IDLE {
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
    let dir = match measurement_folder(&dir) {
        Ok(dir) => dir,
        Err(e) => {
            message(h, e, MB_ICONWARNING);
            return;
        }
    };
    let far = remote(&dir);
    let scale = if far { 0.1 } else { 1.0 };
    if !enough_space(free_space(&dir), scale, far) {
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
    let stop = |why: &str| {
        automation_error(why);
        post(|a| a.quit = !a.unsaved());
    };
    let Some((dir, rest)) = args.split_first().filter(|(d, _)| !d.is_empty()) else {
        return stop("請指定量測資料夾");
    };
    let dir = match measurement_folder(Path::new(dir)) {
        Ok(dir) => dir,
        Err(e) => return stop(e),
    };
    let far = remote(&dir);
    let scale = match scale_for(far, rest) {
        Ok(scale) => scale,
        Err(e) => return stop(e),
    };
    if !enough_space(free_space(&dir), scale, far) {
        return stop("量測資料夾的可用空間不足或無法確認");
    }
    let editors = if far {
        vec![]
    } else {
        known().into_iter().filter_map(|(n, p, a)| Some((n, p?, a))).collect()
    };
    start(Plan { dir, scale, editors, quit: true });
}

fn restore_recent(a: &mut App, recent: fastedit_core::shelf::RecentFiles) {
    if a.recent_files.on && a.recent_files.generation() == recent.generation() {
        a.recent_files.files = recent.files;
    }
}

fn finish_sample(a: &mut App, paths: &[PathBuf]) -> bool {
    a.stats.want = None;
    // A timed-out drain is not permission to discard a still-clean tab.
    // Posted characters may not even have reached the editor queue yet.
    let unsettled = a.stats.typing.take().is_some();
    let measured = a.stats.measured.take();
    let t = a.tab();
    let ours = t.file().is_some_and(|path| paths.contains(path));
    if unsettled || a.tabs.len() != 1 || !(t.buf.is_blank() || ours) || !can_clear(t, measured.filter(|_| ours)) {
        return false;
    }
    a.new_file(a.id());
    !a.unsaved()
}

fn start(p: Plan) {
    let Some(active) = CONTROL.begin() else {
        if p.quit {
            automation_error("已有進行中的量測");
        }
        return;
    };
    let quit = p.quit;
    let worker = std::thread::Builder::new().spawn(move || {
        let dir = p.dir.join(FOLDER);
        let mut r = Report::default();
        // An existing folder is left alone: only files made here are ever deleted.
        let made = SampleDir::create(&dir);
        let mut samples = Samples::default();
        let recent = call(|a| a.recent_files.clone()).ok();
        if let Err(e) = made.as_ref().map_err(|e| e.to_string()).and_then(|_| run(&p, &dir, &mut r, &mut samples)) {
            if quit {
                automation_error(&e);
            }
            r.line(&format!("\r\n量測中斷：{e}"));
            r.bad += 1;
        }
        let paths: Vec<_> = samples.0.iter().map(|(path, _)| path.clone()).collect();
        let safe = call(move |a| {
            if let Some(recent) = recent {
                restore_recent(a, recent);
            }
            finish_sample(a, &paths)
        }).unwrap_or(false);
        if !safe {
            r.fact("量測結束時仍有輸入或其他頁籤內容，已保留", false);
        }
        std::thread::sleep(Duration::from_millis(300));
        if let Ok(ours) = made {
            let cleaned = samples.cleanup();
            let removed = ours.remove();
            if let Err(e) = cleaned.and(removed) {
                r.fact(&format!("量測暫存未能清理（{e}）"), false);
            }
        }
        // Last, so that it can be left out of a photo of the report.
        r.head("啟動時載入的模組");
        let at = boot::own();
        for l in modules::report(at[boot::At::Main as usize], at[boot::At::Frame as usize]) {
            r.line(&l);
        }
        r.finish(quit, &FAILED);
        let written = save_report(&p.dir, format!("\u{FEFF}{}", r.text).as_bytes(), quit);
        let written = if quit { automated_output(&FAILED, written) } else { written };
        post(move |a| {
            let closing = CONTROL.cancelled();
            drop(active);
            finish_report(a, closing, quit, safe, written);
        });
    });
    if let Err(e) = worker {
        if quit {
            automation_error(&format!("無法啟動量測（{e}）"));
        }
        post(move |a| {
            a.tab_mut().buf.message = format!("無法啟動量測（{e}）");
            a.quit = quit && !a.unsaved();
        });
    }
}

fn finish_report(a: &mut App, closing: bool, automatic: bool, safe: bool, written: io::Result<PathBuf>) {
    if !automatic {
        match written {
            Ok(out) if !closing => a.open_file(out),
            Ok(_) => {}
            Err(e) => {
                let why = format!("無法寫入這次的量測結果（{e}）");
                if closing {
                    a.ask(a.id(), crate::app::Ask::Error(why));
                } else {
                    a.tab_mut().buf.message = why;
                }
            }
        }
    }
    if closing {
        a.quit_asked();
    } else if automatic && safe && !a.unsaved() {
        a.quit = true;
    }
}

fn save_report(dir: &Path, bytes: &[u8], automated: bool) -> io::Result<PathBuf> {
    let mut path = dir.join(format!("FastEdit-量測結果-{}.txt", std::process::id()));
    match write_new(&path, bytes) {
        Err(e) if !automated && e.kind() == io::ErrorKind::AlreadyExists => {
            path = dir.join(format!("FastEdit-量測結果-{}.txt", files::unique()));
            write_new(&path, bytes)?;
        }
        other => other?,
    }
    Ok(path)
}

/// A reused process ID or an explicitly supplied output name must not
/// overwrite an existing report, a device or an alternate data stream.
fn write_new(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).share_mode(0)
        .access_mode((FILE_GENERIC_WRITE | DELETE).0).open(files::disk_path(path)?)?;
    if let Err(e) = f.write_all(bytes).and_then(|_| f.sync_all()) {
        let _ = files::delete(&f);
        return Err(e);
    }
    Ok(())
}

#[derive(Default)]
pub struct Stats {
    /// A complete frame must also satisfy this predicate. Its second
    /// argument tells whether the caret's text row is visible.
    pub want: Option<fn(&App, bool) -> bool>,
    pub shown: Option<Instant>,
    draw_key: Option<DrawKey>,
    typing: Option<KeyFrames>,
    // Content is verified separately from the success of a timing sample.
    measured: Option<MeasuredEdit>,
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
        if let Some(key) = &mut a.stats.draw_key {
            key.end = crate::window::trace::key_cpu();
            key.end_draw = crate::process_usage::Submission::last_draw();
        }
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
    fn finish(&mut self, automated: bool, failed: &AtomicBool) {
        // An optional device may be absent. Only missed or incomplete
        // targets affect the exit code, exactly as in the report footer.
        if automated && self.bad != 0 {
            failed.store(true, Ordering::Release);
        }
        self.text += &crate::key_timing::ending(&self.unmeasured, self.bad);
    }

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

fn call<R: Send + 'static>(f: impl FnOnce(&mut App) -> R + Send + 'static) -> Result<R, String> {
    call_before("量測視窗", Instant::now() + LIMIT, f)
}

fn call_before<R: Send + 'static>(
    what: &str, deadline: Instant, f: impl FnOnce(&mut App) -> R + Send + 'static,
) -> Result<R, String> {
    let (tx, rx) = channel();
    post(move |a| {
        if Instant::now() < deadline {
            let _ = tx.send(f(a));
        }
    });
    reply(rx, what, deadline)
}

fn reply<R>(rx: Receiver<R>, what: &str, deadline: Instant) -> Result<R, String> {
    let result = rx.recv_timeout(deadline.saturating_duration_since(Instant::now()));
    match result {
        Ok(value) if Instant::now() < deadline => Ok(value),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) if Instant::now() < deadline => Err("量測視窗已關閉".into()),
        _ => Err(format!("等候「{what}」逾時")),
    }
}

fn wait(what: &str, limit: Duration, mut f: impl FnMut(&mut App) -> bool + Send + Clone + 'static) -> Result<(), String> {
    wait_for(what, limit, move |a| f(a).then_some(()))
}

fn wait_for<R: Send + 'static>(
    what: &str, limit: Duration, f: impl FnMut(&mut App) -> Option<R> + Send + Clone + 'static,
) -> Result<R, String> {
    wait_before(what, Instant::now() + limit, f)
}

fn wait_before<R: Send + 'static>(
    what: &str, deadline: Instant, f: impl FnMut(&mut App) -> Option<R> + Send + Clone + 'static,
) -> Result<R, String> {
    until(what, deadline, |deadline| {
        continuing()?;
        let mut g = f.clone();
        call_before(what, deadline, move |a| g(a))
    })
}

fn until<R>(what: &str, deadline: Instant, mut check: impl FnMut(Instant) -> Result<Option<R>, String>) -> Result<R, String> {
    while Instant::now() < deadline {
        let result = check(deadline)?;
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        if let Some(value) = result {
            return Ok(value);
        }
        std::thread::sleep(left.min(Duration::from_millis(5)));
    }
    Err(format!("等候「{what}」逾時"))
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
    measure_checked(move |a| { act(a); Ok(()) }, ready)
}

fn measure_checked(
    act: impl FnOnce(&mut App) -> Result<(), String> + Send + 'static, ready: fn(&App, bool) -> bool,
) -> Result<(f64, f64), String> {
    measure_with_limit(act, ready, LIMIT)
}

fn measure_with_limit(
    act: impl FnOnce(&mut App) -> Result<(), String> + Send + 'static, ready: fn(&App, bool) -> bool, limit: Duration,
) -> Result<(f64, f64), String> {
    let (sent, started) = start_action(act, ready, limit)?;
    await_frame(sent, started, limit)
}

/// An action can run successfully even when its frame never arrives.
fn start_action(
    act: impl FnOnce(&mut App) -> Result<(), String> + Send + 'static, ready: fn(&App, bool) -> bool, limit: Duration,
) -> Result<(Instant, Instant), String> {
    continuing()?;
    let sent = Instant::now();
    let t = call_before("畫面", sent + limit, move |a| {
        let t = Instant::now();
        a.stats.shown = None;
        a.stats.draw_key = None;
        a.stats.want = Some(ready);
        act(a).inspect_err(|_| a.stats.want = None).map(|_| t)
    }).inspect_err(|_| post(|a| a.stats.want = None))??;
    Ok((sent, t))
}

fn await_frame(sent: Instant, t: Instant, limit: Duration) -> Result<(f64, f64), String> {
    frame_sample(sent, t, limit).map(|key| (key.drawing, key.total))
}

fn frame_sample(sent: Instant, t: Instant, limit: Duration) -> Result<DrawKey, String> {
    // Only a matching, successfully submitted frame sets shown. Read both
    // values in the same message, before the next key can be sent.
    let (s, sample) = wait_before("畫面", sent + limit, |a| a.stats.shown.map(|s| (s, a.stats.draw_key))).inspect_err(|_| {
        // FIFO puts this before our next action. Do not wait on a stalled dispatcher.
        post(|a| a.stats.want = None);
    })?;
    let (drawing, total) = crate::key_timing::action_ms(sent, t, s).ok_or("指令與畫面時間不符")?;
    Ok(DrawKey { drawing, total, ..sample.unwrap_or_default() })
}
#[derive(Clone, Copy)]
struct MeasuredEdit {
    tab: u64,
    token: u64,
    revision: u64,
}

impl MeasuredEdit {
    fn of(t: &crate::tab::Tab) -> Self {
        Self { tab: t.id, token: t.buf.token, revision: t.buf.doc.revision() }
    }
}

fn can_clear(t: &crate::tab::Tab, measured: Option<MeasuredEdit>) -> bool {
    !t.buf.writing() && !t.buf.converting() && !t.view.pending_edits()
        && (!t.buf.doc.dirty() || measured.is_some_and(|m| {
            t.id == m.tab && t.is(crate::tab::Version::Revision(m.token, m.revision))
        }))
}

fn clear_sample(a: &mut App, measured: Option<MeasuredEdit>) -> Result<(), String> {
    if a.tabs.len() != 1 || !can_clear(a.tab(), measured) {
        return Err("量測期間有其他內容，已保留並停止量測".into());
    }
    a.new_file(a.id());
    a.stats.measured = None;
    Ok(())
}

fn open(p: &Path) -> Result<f64, String> {
    let p = p.to_owned();
    call(|a| clear_sample(a, None))??;
    measure_checked(move |a| {
        if a.tabs.len() != 1 || !a.tab().is_unused() {
            return Err("頁籤已有其他內容，已停止量測".into());
        }
        a.open(a.id(), p, false);
        Ok(())
    }, |a, visible| located(a, visible) && a.tab().buf.path.is_some()).map(|(drawing, _)| drawing)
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
// The worker can still be letting go of the lock or the document source.
fn retry_cleanup(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let since = Instant::now();
    loop {
        match action() {
            Err(e) if e.kind() == io::ErrorKind::NotFound && !e.raw_os_error().is_some_and(fastedit_core::watchplan::unreachable) => {
                return Ok(());
            }
            // Access denied, sharing or lock violation, or a directory still
            // being emptied. Never retry our own rejected identity check.
            Err(e) if matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145)) && since.elapsed() < Duration::from_secs(1) => {
                std::thread::sleep(Duration::from_millis(10))
            }
            result => return result,
        }
    }
}

/// Names alone are not ownership: a create can fail, a path can be reused,
/// and the benchmark itself replaces a file in the save and rotation tests.
#[derive(Default)]
struct Samples(Vec<(PathBuf, files::Stamp)>);

fn identifiable(stamp: files::Stamp) -> bool {
    stamp.identity_hint(&stamp)
}

fn same_file(a: files::Stamp, b: files::Stamp) -> bool {
    match (a.identity, b.identity) {
        (Some(x), Some(y)) => x == y,
        (None, None) => a.id == b.id && !matches!(a.id.0, 0 | u32::MAX) && !matches!(a.id.1, 0 | u64::MAX),
        _ => false,
    }
}

/// Keep a directory pinned during use. Recheck its identity after dropping
/// the pin and remove through the checked handle, never recursively by name.
struct SampleDir {
    path: PathBuf,
    pin: File,
    stamp: files::Stamp,
}

impl SampleDir {
    fn create(path: &Path) -> io::Result<Self> {
        Self::create_with(path, Self::identify)
    }

    fn create_with(path: &Path, identify: impl FnOnce(&Path) -> io::Result<Self>) -> io::Result<Self> {
        std::fs::create_dir(path)?;
        // After create_dir a different directory might already be there.
        // Without a verified handle we can only report, never remove by name.
        identify(path).map_err(|e| io::Error::new(e.kind(), format!(
            "無法確認新量測資料夾（{e}），可能留有暫存資料夾。請檢查「{}」後再試", path.file_name().unwrap_or_default().to_string_lossy()
        )))
    }

    fn identify(path: &Path) -> io::Result<Self> {
        let pin = OpenOptions::new().access_mode((FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(path)?;
        let m = pin.metadata()?;
        let stamp = files::Stamp::of(&pin)?;
        if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 || !identifiable(stamp) {
            return Err(io::Error::other("無法辨識量測資料夾，已保留"));
        }
        Ok(Self { path: path.to_owned(), pin, stamp })
    }

    fn remove(self) -> io::Result<()> {
        drop(self.pin);
        retry_cleanup(|| {
            let dir = OpenOptions::new().access_mode((DELETE | FILE_READ_ATTRIBUTES).0).share_mode(0)
                .custom_flags((FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).0).open(&self.path)?;
            let m = dir.metadata()?;
            if !m.is_dir() || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || !same_file(self.stamp, files::Stamp::of(&dir)?)
            {
                return Err(io::Error::other("量測資料夾身分不符，已保留"));
            }
            files::delete(&dir)
        })
    }
}

impl Samples {
    fn create(&mut self, path: &Path) -> io::Result<File> {
        let f = OpenOptions::new().write(true).create_new(true)
            .access_mode((FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE).0).open(path)?;
        match files::Stamp::of(&f) {
            Ok(stamp) if identifiable(stamp) => self.0.push((path.to_owned(), stamp)),
            _ => {
                let _ = files::delete(&f);
                return Err(io::Error::other("無法辨識量測檔案"));
            }
        }
        Ok(f)
    }

    fn owned(&mut self, path: &Path) -> io::Result<&mut (PathBuf, files::Stamp)> {
        self.0.iter_mut().find(|(name, _)| name == path).ok_or_else(|| io::Error::other("未建立量測檔案"))
    }

    fn cleanup(self) -> io::Result<()> {
        let mut result = Ok(());
        for (path, stamp) in self.0 {
            // Check and remove through the same exclusive handle. Still try
            // the remaining files if one was swapped, is busy or disappeared.
            let cleaned = retry_cleanup(|| {
                let f = OpenOptions::new().access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
                    .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&path)?;
                if f.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                    || !same_file(stamp, files::Stamp::of(&f)?)
                {
                    return Err(io::Error::other("量測檔案身分不符，已保留"));
                }
                files::delete(&f)
            });
            result = result.and(cleaned);
        }
        result
    }
}

fn fill(samples: &mut Samples, p: &Path, block: &[u8], len: f64) -> std::io::Result<()> {
    let mut f = samples.create(p)?;
    let mut n = 0;
    while (n as f64) < len {
        if CONTROL.cancelled() {
            return Err(std::io::Error::other("已要求關閉量測視窗"));
        }
        f.write_all(block)?;
        n += block.len();
    }
    f.sync_all()
}

fn run(p: &Plan, dir: &Path, r: &mut Report, samples: &mut Samples) -> Result<(), String> {
    let io = |e: std::io::Error| e.to_string();
    let far = remote(&p.dir);
    machine(r);
    // Everything below is measured with whatever the window ends up drawing with.
    wait("顯示卡切換", LIMIT, |a| a.gfx.card.settled())?;
    let drawing = call(|a| match (a.gfx.on_card, a.gfx.card.log.error) {
        (true, _) => "顯示卡".to_string(),
        (false, Some(e)) => format!("軟體（未切換，錯誤 {e:#010X}）"),
        (false, None) => "軟體".to_string(),
    })?;
    r.line(&format!("以下量測的繪圖方式：{drawing}"));
    let ((w, h), dpi) = call(|a| (a.size, a.dpi))?;
    r.line(&format!("視窗客戶區：{w}×{h} 像素，縮放 {:.0}%", dpi / 96.0 * 100.0));
    r.line(&format!("測試位置：{}，檔案大小比例 {}", if far { "網路磁碟" } else { "本機磁碟" }, p.scale));

    let gb = 1073741824.0 * p.scale;
    let text = log_text();
    let f = |i: usize| dir.join(FILES[i]);
    let t = Instant::now();
    fill(samples, &f(0), text.as_bytes(), 2.0 * gb).map_err(io)?;
    fill(samples, &f(1), &Enc::Big5.encode(&text).unwrap(), 2.0 * gb).map_err(io)?;
    fill(samples, &f(2), &Enc::Utf16Le.encode(&text).unwrap(), gb).map_err(io)?;
    fill(samples, &f(3), text.replace("\r\n", ",").as_bytes(), 0.5 * gb).map_err(io)?;
    fill(samples, &f(4), &text.as_bytes()[..text.find("[W").unwrap_or(100)], 1.0).map_err(io)?;
    r.line(&format!("建立測試檔：{:.0} 秒", t.elapsed().as_secs_f64()));

    let (cold, warm) = if far { (500.0, 500.0) } else { (300.0, 100.0) };
    for (i, name) in [(0, "UTF-8 記錄檔"), (1, "Big5 記錄檔"), (2, "UTF-16 記錄檔"), (3, "超長單行檔")] {
        let len = std::fs::metadata(f(i)).map_err(io)?.len();
        r.head(&format!("{name}，{}", crate::text::size(len)));
        let mut cold_ms = vec![];
        for _ in 0..3 {
            call(|a| clear_sample(a, None))??;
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
        let measured = if i == 0 {
            let edit = typing(r, f(0), len, &text)?;
            zooming(r)?;
            Some(edit)
        } else { None };
        // Last, so that taking things apart changes none of the numbers above.
        if i == 0 || i == 3 {
            breakdown(r)?;
        }
        if measured.is_some() {
            call(move |a| clear_sample(a, measured))??;
        }
        if i == 3 {
            large(r, &f(3), len, far)?;
        }
    }
    sharing(r, dir, samples)?;
    tabs::run(r, dir)?;
    if !far {
        attributes(r, dir, samples)?;
        fill(samples, &f(5), text.as_bytes(), 0.5 * gb).map_err(io)?;
        continuing()?;
        startup(r, &f(4), &f(5), &f(8));
        continuing()?;
        switching(r, &f(4), &f(9));
        continuing()?;
        cards(r, &[("超長單行檔", &f(3)), ("一般記錄檔", &f(5))], &f(9));
        continuing()?;
        compare(p, r, &f(4), &f(5))?;
    }
    continuing()
}

/// Jumps to the end and to 59 other places, while line numbers are still being counted.
fn jumps(r: &mut Report, len: u64, far: bool) -> Result<(), String> {
    call(|a| a.stats.stall = 0.0)?;
    let ms = timed(|a| a.push(Cmd::Move(Move::DocEnd, false)), located)?;
    let t = Instant::now();
    if !call(move |a| a.tab().view.selection() == (len, len) && a.tab().buf.doc.snapshot().len() == len)? {
        return Err("跳轉後的游標或檔案長度與測試檔尾不符".into());
    }
    r.check("跳到檔尾", ms, "毫秒", if far { 500.0 } else { 100.0 });
    wait("建立行號", LIMIT, |a| a.tab().buf.state != State::Loading)?;
    r.line(&format!("參考  行號全部算完：{:.0} 毫秒", t.elapsed().as_secs_f64() * 1e3));
    if let Some(([queued, started, loaded], shown)) = call(|a| a.tab().buf.source.first_tail().zip(a.stats.shown))? {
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
    r.check("畫面最長停頓（跳尾、建立行號、隨機跳 59 處）", call(|a| a.stats.stall)? as f64, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{}", call(|a| a.stats.stall_at.clone())?));
    if len > fastedit_core::SMALL_FILE {
        r.check("記憶體", own_usage()?.working, "MiB", 150.0);
        let (pages, (rows, units)) = call(|a| (a.tab().buf.source.cached_bytes(), a.tab().view.layouts()))?;
        let u = own_usage()?;
        r.line(&format!(
            "參考  記憶體細目：工作集 {:.1} MiB，私有 {:.1} MiB，尖峰工作集 {:.1} MiB，頁面快取 {pages} 位元組，排版快取 {rows} 列 {units} 字",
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
    })??;
    for (i, what) in ["排版快取（含整理堆積）", "頁面快取", "繪圖目標"].iter().enumerate() {
        r.line(&format!(
            "參考  清掉{what}：私有記憶體減少 {:.1} MiB，工作集減少 {:.1} MiB",
            v[i].private - v[i + 1].private,
            v[i].working - v[i + 1].working
        ));
    }
    r.line(&format!("參考  其餘：私有記憶體 {:.1} MiB，工作集 {:.1} MiB", v[3].private, v[3].working));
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
            clear_sample(a, None)?;
            a.tab_mut().view.drop_layouts();
            Ok::<_, String>(())
        })??;
        open(file)?;
        jumps(r, len, far)?;
        breakdown(r)
    })
}

/// Runs `f` with the client area as large as `LARGE`, then gives the window back its size.
fn enlarged(r: &mut Report, f: impl FnOnce(&mut Report) -> Result<(), String>) -> Result<(), String> {
    let hwnd = HWND(call(|a| a.hwnd.0 as isize)? as _);
    let mut was = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut was) }.map_err(|e| e.to_string())?;
    // Resize twice because wrapping the menu may change the client area.
    // Failure at any point after the first resize still requires restoration.
    let measured = (|| {
        for _ in 0..2 {
            let (mut outer, mut inner) = (RECT::default(), RECT::default());
            unsafe { GetWindowRect(hwnd, &mut outer) }.map_err(|e| e.to_string())?;
            unsafe { GetClientRect(hwnd, &mut inner) }.map_err(|e| e.to_string())?;
            let w = LARGE.0 as i32 + (outer.right - outer.left) - inner.right;
            let h = LARGE.1 as i32 + (outer.bottom - outer.top) - inner.bottom;
            unsafe { SetWindowPos(hwnd, None, 0, 0, w, h, SWP_NOZORDER | SWP_NOACTIVATE) }
                .map_err(|e| format!("無法放大量測視窗（{e}）"))?;
        }
        let (w, h) = call(|a| a.size)?;
        r.line(&format!("參考  實際客戶區：{w}×{h} 像素"));
        if (w, h) != LARGE {
            return Err(format!("無法設定指定客戶區 {}×{}，未執行大視窗量測", LARGE.0, LARGE.1));
        }
        r.fact("視窗已放大到指定大小", true);
        f(r)
    })();
    let (w, h) = (was.right - was.left, was.bottom - was.top);
    let restored = unsafe { SetWindowPos(hwnd, None, was.left, was.top, w, h, SWP_NOZORDER | SWP_NOACTIVATE) }
        .map_err(|e| e.to_string()).and_then(|_| {
            let mut actual = RECT::default();
            unsafe { GetWindowRect(hwnd, &mut actual) }.map_err(|e| e.to_string())?;
            if actual != was { return Err("位置或大小不符".into()); }
            Ok(())
        });
    after_resize(measured, restored)
}

fn after_resize(measured: Result<(), String>, restored: Result<(), String>) -> Result<(), String> {
    match restored {
        Ok(()) => measured,
        Err(why) => {
            let first = measured.err().map_or_else(String::new, |e| format!("{e}。"));
            Err(format!("{first}無法還原量測視窗（{why}）"))
        }
    }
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

fn fresh_output(base: &Path) -> Result<PathBuf, String> {
    let out = base.with_extension(files::unique());
    match out.try_exists() {
        Ok(false) => Ok(out),
        _ => Err("無法確認子行程的結果檔尚未存在".into()),
    }
}

// Internal runs pass an exclusive file handle as stdout. Only the original
// file is deleted, including when the child fails after writing its report.
// Standalone --bench-start still requires an exclusively created disk file.
const REPORT_STREAM: &str = ":FastEdit-benchmark-output:";
const REPORT_ID: &str = "FASTEDIT_BENCH_OUTPUT_ID";

fn new_output(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).create_new(true).share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0).open(files::disk_path(path)?)
}

fn output_id(f: &File) -> io::Result<String> {
    let stamp = files::Stamp::of(f)?;
    if !identifiable(stamp) || f.metadata()?.file_attributes() & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY).0 != 0 {
        return Err(io::Error::other("無法辨識子行程量測結果檔"));
    }
    Ok(format!("{:?}-{:?}", stamp.id, stamp.identity))
}

fn write_report_stream(f: &mut File, expected: &str, bytes: &[u8]) -> io::Result<()> {
    if output_id(f)? != expected || f.metadata()?.len() != 0 {
        return Err(io::Error::other("子行程量測結果檔身分或大小不符"));
    }
    f.write_all(bytes)?;
    f.sync_all()
}

pub(super) fn write_child(path: &Path, text: &str) -> io::Result<()> {
    use std::os::windows::io::AsHandle;
    let report = format!("{text}\r\nFastEdit\t{}\r\n", std::process::id());
    if path != Path::new(REPORT_STREAM) {
        return write_new(path, report.as_bytes());
    }
    let expected = std::env::var(REPORT_ID).map_err(io::Error::other)?;
    let stream = io::stdout();
    if HANDLE(stream.as_raw_handle()).is_invalid() {
        return Err(io::Error::other("未取得子行程量測結果檔"));
    }
    let mut f = File::from(stream.as_handle().try_clone_to_owned()?);
    write_report_stream(&mut f, &expected, report.as_bytes())
}

fn measure_child(file: &Path, base: &Path, how: Option<&str>) -> Result<(Spawned, File), String> {
    let path = fresh_output(base)?;
    let io = |e: io::Error| e.to_string();
    let out = new_output(&path).map_err(io)?;
    let mut cmd = Command::new(std::env::current_exe().map_err(io)?);
    cmd.arg("--bench-start").arg(REPORT_STREAM).arg(file).args(how)
        .env(REPORT_ID, output_id(&out).map_err(io)?).stdout(out.try_clone().map_err(io)?);
    Ok((spawn(&mut cmd).map_err(io)?, out))
}

fn finish_output(mut out: File, pid: u32, ended: Result<(), String>) -> Result<String, String> {
    ended?;
    read_child_report(&mut out, pid).map_err(|e| format!("未取得本次子行程的結果（{e}）"))
}

fn read_child_report(f: &mut File, pid: u32) -> io::Result<String> {
    use std::io::{Read, Seek};
    f.rewind()?;
    let attrs = f.metadata()?.file_attributes();
    if attrs & (FILE_ATTRIBUTE_REPARSE_POINT | FILE_ATTRIBUTE_DIRECTORY).0 != 0 {
        return Err(io::Error::other("量測結果檔不是一般檔案"));
    }
    let mut text = String::new();
    const MAX_REPORT: u64 = 1 << 20;
    f.take(MAX_REPORT + 1).read_to_string(&mut text)?;
    if text.len() as u64 > MAX_REPORT {
        return Err(io::Error::other("量測結果檔過大"));
    }
    let trailer = format!("\r\nFastEdit\t{pid}\r\n");
    if !text.ends_with(&trailer) {
        return Err(io::Error::other("量測結果不完整或行程不符"));
    }
    text.truncate(text.len() - trailer.len());
    Ok(text)
}

/// Runs this program again to measure something in a process of its own, where the
/// graphics driver is loaded from cold, or not at all.
fn child(r: &mut Report, how: &str, file: &Path, out: &Path) -> Result<(), String> {
    continuing()?;
    let (mut s, out) = measure_child(file, out, Some(how))?;
    // Leave time for the driven child to write its own timeout diagnostic and exit.
    let ended = reap_with(&mut s.child, LIMIT + Duration::from_secs(15), ChildKind::Window(file), &CONTROL);
    let text = finish_output(out, s.child.id(), ended)?;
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
    // how() accepted exactly four arguments, including the requested document.
    let target = files::disk_path(Path::new(&args[2]));
    let Some(active) = CONTROL.begin() else { return };
    let worker = std::thread::Builder::new().spawn(move || {
        let mut r = Report::default();
        let done = match &target {
            Err(e) => Err(format!("無法辨識量測檔案（{e}）")),
            Ok(file) if how == "switch" => switch_run(&mut r, file.clone()),
            Ok(file) => draw_run(&mut r, how == "draw-hardware", file.clone()),
        };
        if let Err(e) = done {
            r.line(&format!("    未能量測：{e}"));
            r.bad += 1;
        }
        let text = format!("{}\n{}", crate::key_timing::child_head(r.bad, &r.unmeasured), r.text);
        let opening_failed = automation_failed();
        if !opening_failed {
            let _ = automated_output(&FAILED, write_child(&out, &text));
        }
        post(move |a| {
            drop(active);
            // Even after a report failure, discard only a verified synthetic edit.
            match target {
                Ok(path) => finish_driven(a, &path, opening_failed),
                Err(_) => a.quit = !a.unsaved(),
            }
        });
    });
    if let Err(e) = worker {
        automation_error(&format!("無法啟動子行程量測（{e}）"));
        post(|a| a.quit = !a.unsaved());
    }
}

fn driven_target(a: &App, path: &Path) -> bool {
    let t = a.tab();
    a.tabs.len() == 1 && t.buf.path.as_deref() == Some(path) && t.buf.wanted().is_none()
        && !a.unsaved() && !t.buf.converting() && t.buf.doc.snapshot().enc == Enc::Utf8
        && t.view.selection() == (t.view.caret, t.view.caret)
}

fn finish_driven(a: &mut App, path: &Path, opening_failed: bool) {
    let measured = a.stats.measured.take();
    if !opening_failed && measured.is_some() && a.tab().buf.path.as_deref() == Some(path) && a.tab().buf.doc.dirty() {
        let _ = clear_sample(a, measured);
    }
    a.quit = !a.unsaved();
    if !a.quit {
        a.tab_mut().buf.message = "量測期間另有內容，已保留並取消結束程式".into();
    }
}

/// A key press or a wheel step, taking turns. Count only successfully posted keys.
fn input(h: HWND, i: u32) -> Result<Option<char>, String> {
    let (message, w, key) = match i % 4 {
        0 => (WM_CHAR, 'a' as usize, Some('a')),
        1 => (WM_MOUSEWHEEL, (-120i16 as u16 as usize) << 16, None),
        2 => (WM_CHAR, '中' as usize, Some('中')),
        _ => (WM_MOUSEWHEEL, 120 << 16, None),
    };
    // SAFETY: a single character or wheel delta sent to our window, no pointer.
    unsafe { PostMessageW(Some(h), message, WPARAM(w), LPARAM(0)) }
        .map_err(|e| format!("無法送出測試輸入（{e}）"))?;
    Ok(key)
}

/// The longest stall since the last call, and its details.
fn stall() -> Result<(f64, String), String> {
    call(take_stall)
}

fn take_stall(a: &mut App) -> (f64, String) {
    (std::mem::take(&mut a.stats.stall) as f64, std::mem::take(&mut a.stats.stall_at))
}

const AFTER_SWITCH: &str = "換的那一刻到之後 1 秒，畫面最長停頓";
const SWITCHED: &str = "已換成顯示卡繪圖";

/// The original target plus only keys accepted by the window or its message queue.
struct DrivenInput {
    tabs: usize,
    file: PathBuf,
    before: MeasuredEdit,
    start: u64,
    len: u64,
    expected: String,
}

impl DrivenInput {
    fn start(a: &mut App, file: PathBuf) -> Option<Self> {
        if !driven_target(a, &file) {
            return None;
        }
        a.stats.measured = None;
        let t = a.tab();
        Some(Self {
            tabs: 1, file, before: MeasuredEdit::of(t), start: t.view.caret, len: t.buf.doc.snapshot().len(), expected: String::new(),
        })
    }

    fn original(a: &App, file: &Path, before: MeasuredEdit, tabs: usize) -> bool {
        let t = a.tab();
        a.tabs.len() == tabs && t.buf.path.as_deref() == Some(file) && t.buf.wanted().is_none()
            && (t.id, t.buf.token) == (before.tab, before.token) && !t.buf.writing() && !t.buf.converting()
    }

    fn check(&self, a: &App) -> Result<Option<MeasuredEdit>, String> {
        if !Self::original(a, &self.file, self.before, self.tabs) {
            return Err("量測輸入的文件已變更".into());
        }
        let t = a.tab();
        let after = MeasuredEdit::of(t);
        // A posted WM_CHAR can still be outside the editor queue. Its revision
        // must also have arrived, even when there are no pending edits yet.
        // A posted Return inserts CRLF in a single revision.
        let count = self.expected.chars().count() - self.expected.matches("\r\n").count();
        let delta = after.revision.checked_sub(self.before.revision);
        if t.view.pending() != 0 || t.view.comp.is_some() || delta.is_some_and(|n| n < count as u64) {
            return Ok(None);
        }
        let end = self.start.checked_add(self.expected.len() as u64).ok_or("量測輸入位置超出範圍")?;
        if !t.buf.doc.dirty() || t.view.selection() != (end, end) {
            return Err("量測逐鍵輸入未完成或游標位置不符".into());
        }
        checked_keys(self.before, after, count, t.buf.doc.snapshot(), self.start, self.len, self.expected.as_bytes()).map(Some)
    }

    fn drain(self, limit: Duration) -> Result<(), String> {
        let input = std::sync::Arc::new(self);
        // Ignore cancellation during cleanup, but bound even a nonresponding
        // window. A late job cannot authorize discarding anything.
        until("量測輸入", Instant::now() + limit, |deadline| {
            let input = input.clone();
            let (tx, rx) = channel();
            post(move |a| {
                if Instant::now() >= deadline {
                    return;
                }
                let checked = input.check(a);
                if Instant::now() < deadline && tx.send(checked.clone()).is_ok() {
                    if let Ok(Some(edit)) = checked {
                        a.stats.measured = Some(edit);
                    }
                }
            });
            reply(rx, "量測輸入", deadline)?
        }).map(|_| ())
    }

    fn finish<T>(self, result: Result<T, String>) -> Result<T, String> {
        let verified = if self.expected.is_empty() { Ok(()) } else { self.drain(Duration::from_secs(5)) };
        result.and_then(|sample| {
            continuing()?;
            verified.map(|_| sample)
        })
    }
}

fn switch_run(r: &mut Report, file: PathBuf) -> Result<(), String> {
    wait("開檔", LIMIT, |a| a.tab().buf.path.is_some() && a.frame_complete)?;
    let (hwnd, sample) = call(move |a| {
        Some((a.hwnd.0 as isize, DrivenInput::start(a, file)?))
    })?.ok_or("切換量測前檔案或游標位置不符")?;
    switch_keys(sample, |i| input(HWND(hwnd as _), i), |send| switching_input(r, send))
}

fn switch_keys(
    mut sample: DrivenInput, mut input: impl FnMut(u32) -> Result<Option<char>, String>,
    run: impl FnOnce(&mut dyn FnMut() -> Result<(), String>) -> Result<(), String>,
) -> Result<(), String> {
    let mut i = 0;
    let result = run(&mut || {
        if let Some(key) = input(i)? {
            sample.expected.push(key);
        }
        i += 1;
        Ok(())
    });
    sample.finish(result)
}

fn switching_input(r: &mut Report, mut send: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let software = own_usage()?;
    stall()?;
    let t = Instant::now();
    while call(|a| a.gfx.card.under_way())? && t.elapsed() < Duration::from_secs(60) {
        continuing()?;
        send()?;
        std::thread::sleep(Duration::from_millis(15));
    }
    continuing()?;
    let (during, during_at) = stall()?;
    let (ready, ms, error) = call(|a| (a.gfx.card.ready() || a.gfx.on_card, a.gfx.card.log.prepared_ms, a.gfx.card.log.error))?;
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
    after_switch(&CONTROL, send)?;
    let (after, after_at) = stall()?;
    let (moved, frame, still) = call(|a| {
        let log = &a.gfx.card.log;
        let moved = log.switched.zip(log.started).map_or(0.0, |(to, from)| (to - from).as_secs_f64() * 1e3);
        (moved, log.frame_ms, a.gfx.on_card)
    })?;
    r.line(&format!("參考  第一個完整畫面到換成顯示卡：{moved:.0} 毫秒（含模擬輸入的時間）"));
    r.line(&format!("參考  換後第一個畫面：{frame:.1} 毫秒"));
    r.check(AFTER_SWITCH, after, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{after_at}"));
    r.fact(SWITCHED, still);
    let card = own_usage()?;
    r.line(&format!(
        "參考  記憶體：換之前工作集 {:.1} MiB、私有 {:.1} MiB；換之後工作集 {:.1} MiB、私有 {:.1} MiB",
        software.working, software.private, card.working, card.private
    ));
    Ok(())
}

fn after_switch(control: &Control, mut send: impl FnMut() -> Result<(), String>) -> Result<(), String> {
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(1) {
        control.continuing()?;
        send()?;
        std::thread::sleep(Duration::from_millis(15));
    }
    control.continuing()
}

/// Unlike switching, this child explicitly requires a hardware draw. A
/// missing device explains the missing numbers but still fails this run.
fn hardware_draw(r: &mut Report, on: bool, error: Option<i32>) -> Result<(), String> {
    if on {
        return Ok(());
    }
    let why = error.map_or_else(String::new, |e| format!("，錯誤 {e:#010X}"));
    if error.is_some_and(crate::card::no_card) {
        r.unmeasured.push(format!("大視窗顯示卡繪圖{why}"));
    }
    Err(format!("顯示卡不可用（未切換{why}），沒有數字"))
}

fn draw_run(r: &mut Report, card: bool, file: PathBuf) -> Result<(), String> {
    wait("開檔", LIMIT, |a| a.tab().buf.path.is_some() && a.tab().buf.state != State::Loading)?;
    call(|a| a.make_copy(a.id()))?;
    wait("本機副本", LIMIT, |a| a.tab().buf.state == State::Ready)?;
    enlarged(r, |r| {
        if card {
            call(|a| a.gfx.set_card(true))?;
        }
        timed(|a| a.push(Cmd::ScrollTo(0.5)), scrolled)?;
        if card {
            let (on, error) = call(|a| (a.gfx.on_card, a.gfx.card.log.error))?;
            hardware_draw(r, on, error)?;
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
        let (sample, before, rows, paints) = call(move |a| {
            let t = a.tab();
            if t.buf.state != State::Ready || t.view.caret == 0 || t.view.caret >= t.buf.doc.snapshot().len() {
                return None;
            }
            Some((DrivenInput::start(a, file)?, a.body_reuses, a.row_repaints, a.stats.complete))
        })?.ok_or("大視窗輸入前檔案或游標位置不符")?;
        let samples = draw_keys(sample, LIMIT)?;
        let keys = samples.len() as u64;
        let (layouts, (pause, detail), kept, partial, frames) = call(move |a| {
            (take_layouts(), take_stall(a), a.body_reuses - before, a.row_repaints - rows, a.stats.complete - paints)
        })?;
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
        let typing: Vec<_> = samples.iter().map(|key| key.drawing).collect();
        let mut elapsed: Vec<_> = samples.iter().map(|key| key.total).collect();
        for detail in key_details(&samples) {
            r.line(&format!("參考  {detail}"));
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
        r.line(&format!("    記憶體：工作集 {:.1} MiB，私有 {:.1} MiB", u.working, u.private));
        r.check("大視窗工作集", u.working, "MiB", 150.0);
        r.fact("    量測期間繪圖方式沒有改變", call(|a| a.gfx.on_card)? == card);
        Ok(())
    })
}

fn draw_keys(mut sample: DrivenInput, limit: Duration) -> Result<Vec<DrawKey>, String> {
    let mut samples = Vec::with_capacity(200);
    let result = (|| {
        for i in 0..200 {
            let c = ['a', '中', ' ', 'z'][i % 4];
            let before = sample.before;
            let file = sample.file.clone();
            let at = sample.start.checked_add(sample.expected.len() as u64).ok_or("量測輸入位置超出範圍")?;
            let sent_cycles = crate::window::trace::process_cycles();
            let (sent, started) = start_action(move |a| {
                a.stats.draw_key = Some(DrawKey { sent_cycles, start: crate::window::trace::key_cpu(), ..DrawKey::default() });
                continuing()?;
                let t = a.tab();
                let revision = t.buf.doc.revision();
                if !DrivenInput::original(a, &file, before, 1) || revision.checked_sub(before.revision) != Some(i as u64)
                    || t.view.selection() != (at, at) || t.view.pending_edits()
                {
                    return Err("大視窗輸入期間檔案或游標位置已變更".into());
                }
                if i == 0 {
                    take_stall(a);
                    take_layouts();
                }
                a.push(Cmd::Insert(c.into(), fastedit_core::EditKind::Typing));
                if a.tab().buf.doc.revision() == revision && !a.tab().view.pending_edits() {
                    return Err("大視窗未能輸入測試按鍵".into());
                }
                Ok(())
            }, located, limit)?;
            sample.expected.push(c);
            samples.push(frame_sample(sent, started, limit)?);
        }
        Ok(samples)
    })();
    sample.finish(result)
}

// ---- Starting up -----------------------------------------------------------------------

/// How long a process started here may take to end.
const CHILD_LIMIT: Duration = Duration::from_secs(30);

enum ChildKind<'a> {
    // Only cmd /c exit and --bench-exit cannot own a document.
    Probe,
    Window(&'a Path),
    Editor,
}

const POLL: Duration = Duration::from_millis(50);

/// Wait only up to the original deadline. An editor can acquire real input
/// even in a measurement, so forcibly reap only the noninteractive probes.
fn reap_with(c: &mut Child, limit: Duration, kind: ChildKind<'_>, control: &Control) -> Result<(), String> {
    let handle = HANDLE(c.as_raw_handle());
    let start = Instant::now();
    let why = loop {
        if control.cancelled() {
            break "已要求關閉量測視窗".to_string();
        }
        let remaining = limit.saturating_sub(start.elapsed());
        let next = remaining.min(POLL).as_millis() as u32;
        // SAFETY: c owns the process handle throughout both bounded waits.
        match unsafe { WaitForSingleObject(handle, next) } {
            WAIT_OBJECT_0 => {
                let status = c.wait().map_err(|e| e.to_string())?;
                return if status.success() { Ok(()) } else { Err(format!("子行程未正常結束（{status}）")) };
            }
            WAIT_TIMEOUT if start.elapsed() < limit => continue,
            WAIT_TIMEOUT => break format!("超過 {} 秒沒有結束", limit.as_secs()),
            _ => break "無法等候子行程".into(),
        }
    };
    if matches!(c.try_wait(), Ok(Some(_))) {
        return Err(why);
    }
    match kind {
        ChildKind::Probe => {
            let _ = c.kill();
            if unsafe { WaitForSingleObject(handle, 5000) } != WAIT_OBJECT_0 {
                return Err(format!("{why}，子行程未能結束"));
            }
        }
        ChildKind::Window(file) => {
            let name = file.file_name().ok_or("沒有量測檔名")?.to_string_lossy();
            if let Some(h) = window_of(c.id(), &name) {
                let _ = close_editor(c, h, &name);
            }
            // Never force a window with unexpected input to disappear.
            if unsafe { WaitForSingleObject(handle, 1000) } != WAIT_OBJECT_0 {
                return Err(format!("{why}，量測子視窗未結束，已保留"));
            }
        }
        ChildKind::Editor => return Err(format!("{why}，編輯器未結束，已保留")),
    }
    Err(why)
}

struct Spawned {
    child: Child,
    /// The time just before the call that starts the process.
    before: u64,
    /// Milliseconds after `before`: when Windows says the process was created, and when the call returned.
    created: Option<f64>,
    returned: Option<f64>,
}
fn spawn(c: &mut Command) -> std::io::Result<Spawned> {
    let before = boot::now();
    let child = c.spawn()?;
    let after = boot::now();
    let born = boot::times(HANDLE(child.as_raw_handle())).0;
    Ok(Spawned { child, before, created: born.and_then(|t| boot::since(before, t)), returned: boot::since(before, after) })
}

/// For a program that only starts and ends: when the call returned and when the process ended.
fn start_and_end(c: &mut Command) -> Result<(f64, f64), String> {
    continuing()?;
    let mut s = spawn(c).map_err(|e| e.to_string())?;
    reap_with(&mut s.child, CHILD_LIMIT, ChildKind::Probe, &CONTROL)?;
    let ended = boot::times(HANDLE(s.child.as_raw_handle())).1;
    let elapsed = ended.and_then(|t| boot::since(s.before, t)).ok_or("未記錄行程結束時間")?;
    Ok((s.returned.ok_or("未記錄建立行程的呼叫返回時間")?, elapsed))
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
    fn rows(&self) -> Vec<Option<(f64, Option<f64>)>> {
        let mut v = vec![Some((self.created, Some(self.created))), Some((self.returned, Some(self.returned)))];
        let mut last = Some(self.created);
        for at in self.at {
            v.push(at.map(|t| (t, last.map(|l| t - l))));
            last = at;
        }
        v
    }
}

fn start_once(file: &Path, out: &Path, how: Option<&str>) -> Result<Start, String> {
    continuing()?;
    let (mut s, out) = measure_child(file, out, how)?;
    let ended = reap_with(&mut s.child, CHILD_LIMIT, ChildKind::Window(file), &CONTROL);
    let text = finish_output(out, s.child.id(), ended)?;
    let value = |name: &str| text.lines().find_map(|l| l.split_once('\t').filter(|p| p.0 == name).map(|p| p.1));
    let created = s.created.ok_or("未記錄行程建立時間")?;
    let returned = s.returned.ok_or("未記錄建立行程的呼叫返回時間")?;
    let at = boot::NAMES.map(|name| value(name)?.parse::<f64>().ok().map(|ms| created + ms).filter(|ms| ms.is_finite()));
    if at[boot::At::Frame as usize].is_none() {
        return Err("結果不完整".into());
    }
    let drawn_by = value(boot::DRAWN_BY).unwrap_or("未記錄").to_string();
    Ok(Start { created, returned, at, drawn_by })
}

/// One line per step, one column per group of starts, each the median of its group.
fn table(r: &mut Report, columns: &[(&str, &[Start])]) {
    let rows: Vec<Vec<_>> = columns.iter().map(|c| c.1.iter().map(Start::rows).collect()).collect();
    for (i, name) in ["行程建立", "建立行程的呼叫返回"].into_iter().chain(boot::NAMES).enumerate() {
        let mut line = format!("    {name}");
        for ((title, _), starts) in columns.iter().zip(&rows) {
            let v: Option<Vec<_>> = starts.iter().map(|s| s[i]).collect();
            line += &match v {
                Some(v) => {
                    let total = median(v.iter().map(|p| p.0).collect());
                    let segment = v.iter().map(|p| p.1).collect::<Option<Vec<_>>>()
                        .map_or_else(|| "未記錄".to_string(), |parts| format!("{:.1}", median(parts)));
                    format!("\t{title} 累計 {total:.1}（本段 {segment}）")
                }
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
        continuing()?;
        let mut cmd = Command::new(system()?.join("cmd.exe"));
        windows.push(start_and_end(cmd.args(["/d", "/c", "exit"]).creation_flags(CREATE_NO_WINDOW.0))?);
        empty.push(start_and_end(Command::new(&own).arg("--bench-exit"))?);
        usual.push(start_once(small, out, None)?);
        hardware.push(start_once(small, out, Some("hardware"))?);
        software.push(start_once(small, out, Some("software"))?);
    }
    r.line("對照：只啟動就結束（3 次中位數）：");
    for (name, v) in [("Windows 內建 cmd.exe /d /c exit", windows), ("本量測程式，進入 main 就結束", empty)] {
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
    continuing()?;
    let q = q.to_string();
    let t = Instant::now();
    let snap = call(|a| a.tab().buf.doc.snapshot().clone())?;
    let query = fastedit_core::search::Query::new(&q, snap.enc, true).map_err(|c| c.to_string())?;
    let found = query.count(&snap, files::threads(), &CONTROL.cancel_search).map_err(|e| e.to_string())?;
    continuing()?;
    Ok((t.elapsed().as_secs_f64(), found))
}

fn typing(r: &mut Report, file: PathBuf, len: u64, block: &str) -> Result<MeasuredEdit, String> {
    let (line, start) = crate::key_timing::middle(block, len).ok_or("測試記錄檔長度不符")?;
    let before = call(|a| {
        take_stall(a);
        crate::window::trace::take_labels();
        activity(a)
    })?;
    let t = Instant::now();
    call(|a| a.make_copy(a.id()))?;
    wait("本機副本", LIMIT, |a| matches!(a.tab().buf.state, State::Ready))?;
    r.line(&format!("參考  建立可編輯的本機副本：{:.1} 秒", t.elapsed().as_secs_f64()));
    // Include the switch to the editable copy. Never accept a frame from
    // before the jump, or reset an unreported stall before the first key.
    let ms = timed(move |a| a.push(Cmd::GotoLine(line)), located)?;
    let ((pause, detail), after, [made, reused, direct]) =
        call(|a| (take_stall(a), activity(a), crate::window::trace::take_labels()))?;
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
fn type_keys(r: &mut Report, place: &str, targets: &[PathBuf], len: u64, start: u64) -> Result<MeasuredEdit, String> {
    let targets = targets.iter().map(|p| files::disk_path(p)).collect::<std::io::Result<Vec<_>>>().map_err(|e| e.to_string())?;
    let (hwnd, before, file, tabs) = call(move |a| {
        let t = a.tab();
        let doc = &t.buf.doc;
        let snap = doc.snapshot();
        if !t.buf.path.as_ref().is_some_and(|p| targets.contains(p)) || t.buf.state != State::Ready
            || doc.dirty() || snap.len() != len || snap.enc != Enc::Utf8 || snap.cr_only() || !t.buf.crlf
            || t.view.pending() != 0 || t.view.comp.is_some() || t.view.selection() != (start, start)
        {
            return None;
        }
        let before = MeasuredEdit::of(t);
        let file = t.buf.path.clone()?;
        a.stats.measured = None;
        a.stats.typing = Some(KeyFrames::new((before.tab, before.token), before.revision));
        Some((a.hwnd.0 as isize, before, file, a.tabs.len()))
    })?.ok_or("輸入前的檔案、編碼或游標位置與測試資料不符")?;
    let mut expected = String::new();
    let mut sent = Vec::with_capacity(KEYS);
    let mut posted = Ok(());
    for i in 0..KEYS {
        if let Err(e) = continuing() {
            posted = Err(e);
            break;
        }
        let c = if i % 50 == 49 { '\r' } else { ['a', '中', ' ', 'z'][i % 4] };
        let prior = expected.len();
        if c == '\r' {
            expected.push_str("\r\n");
        } else {
            expected.push(c);
        }
        sent.push(Instant::now());
        // SAFETY: the benchmark's own window, with a single UTF-16 unit and no pointer.
        let result = unsafe { PostMessageW(Some(HWND(hwnd as _)), WM_CHAR, WPARAM(c as usize), LPARAM(0)) };
        if let Err(e) = result {
            expected.truncate(prior);
            sent.pop();
            posted = Err(format!("無法送出測試按鍵（{e}）"));
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let complete = posted.and_then(|_| wait("最後一個按鍵的畫面", Duration::from_secs(5), |a| {
        let t = a.tab();
        t.view.pending() == 0 && a.stats.typing.as_ref().is_some_and(|s| s.complete((t.id, t.buf.token), t.buf.doc.revision()))
    }));
    if let Err(why) = complete {
        let input = DrivenInput { tabs, file, before, start, len, expected };
        return Err(finish_interrupted_keys(input, why, Duration::from_secs(5)));
    }
    let (sample, after, typed, snap, (pause, detail)) = call(|a| {
        let sample = a.stats.typing.take();
        let t = a.tab();
        let doc = &t.buf.doc;
        (sample, MeasuredEdit::of(t), doc.dirty(), doc.snapshot().clone(), take_stall(a))
    })?;
    // Record only the verified revision, even when frame counts are invalid.
    let verified = checked_keys(before, after, sent.len(), &snap, start, len, expected.as_bytes());
    if typed && verified.is_ok() {
        call(move |a| a.stats.measured = Some(after))?;
    }
    verified?;
    let Some((mut keys, mut frames)) = sample.and_then(|s| s.elapsed(&sent, (after.tab, after.token), after.revision)) else {
        return Err("未能核對每次按鍵和顯示畫面".into());
    };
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
    Ok(after)
}

fn finish_interrupted_keys(input: DrivenInput, why: String, limit: Duration) -> String {
    if !input.expected.is_empty() {
        if let Err(e) = input.drain(limit) {
            return format!("{why}。無法核對已送出的輸入（{e}），已保留文件");
        }
    }
    // A verified edit is still guarded by its tab, token and revision when
    // finish_sample runs. A later edit invalidates that permission.
    post(|a| a.stats.typing = None);
    why
}

fn checked_keys(
    before: MeasuredEdit, after: MeasuredEdit, count: usize, snap: &fastedit_core::Snapshot, start: u64, len: u64, bytes: &[u8],
) -> Result<MeasuredEdit, String> {
    if count == 0 || (before.tab, before.token) != (after.tab, after.token)
        || after.revision.checked_sub(before.revision) != Some(count as u64)
    {
        return Err("輸入測試的文件或版本不符".into());
    }
    verify_typed(snap, start, len, bytes)?;
    Ok(after)
}

fn verify_typed(snap: &fastedit_core::Snapshot, start: u64, len: u64, bytes: &[u8]) -> Result<(), String> {
    // All inserted bytes are in memory. Never block the UI on an unexpected file span.
    if snap.enc != Enc::Utf8 || snap.len().checked_sub(len) != Some(bytes.len() as u64) || start > len
        || snap.read(start, start + bytes.len() as u64, fastedit_core::Access::Cached).as_deref() != Some(bytes)
    {
        return Err("輸入測試未完成或內容不符".into());
    }
    Ok(())
}

fn observed(start: Instant, event: Option<Instant>) -> Option<Duration> {
    event?.checked_duration_since(start)
}

/// Another program must be able to keep writing, and we must notice.
fn sharing(r: &mut Report, dir: &Path, samples: &mut Samples) -> Result<(), String> {
    r.head("與其他程式共用檔案");
    let p = dir.join(FILES[7]);
    samples.create(&p).and_then(|mut f| f.write_all("第一行\r\n".repeat(1000).as_bytes())).map_err(|e| e.to_string())?;
    open(&p)?;
    wait("載入", LIMIT, |a| a.tab().buf.state != State::Loading)?;
    std::thread::sleep(Duration::from_millis(1100));
    let step = |name: &str, f: &mut dyn FnMut() -> std::io::Result<()>, r: &mut Report| -> Result<(), String> {
        continuing()?;
        let id = call(|a| {
            a.stats.external_at = None;
            (a.id(), a.tab().buf.token)
        })?;
        let t = Instant::now();
        r.fact(&format!("開著檔案時，其他程式可以{name}"), f().is_ok());
        let seen = wait_for("偵測", Duration::from_secs(5), move |a| {
            let b = &a.tab().buf;
            if (a.id(), b.token) != id || b.external.is_none() {
                return None;
            }
            observed(t, a.stats.external_at)
        });
        r.check(&format!("偵測到{name}"), seen.map_or(99.0, |d| d.as_secs_f64()), "秒", 2.0);
        continuing()
    };
    let mut edit = |append: bool| -> io::Result<()> {
        let mut f = OpenOptions::new().read(true).write(!append).append(append).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&p)?;
        if !same_file(samples.owned(&p)?.1, files::Stamp::of(&f)?) {
            return Err(io::Error::other("量測檔案身分不符"));
        }
        if append { f.write_all(b"x\r\n") } else { f.set_len(10) }
    };
    step("新增內容", &mut || edit(true), r)?;
    step("截短", &mut || edit(false), r)?;
    let away = p.with_extension("old");
    step("輪替", &mut || {
        let owned = samples.owned(&p)?;
        let file = OpenOptions::new().access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
            .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE).0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&p)?;
        if !same_file(owned.1, files::Stamp::of(&file)?) {
            return Err(io::Error::other("量測檔案身分不符"));
        }
        files::rotate_sample(&file, &away)?;
        owned.0 = away.clone();
        samples.create(&p)?.write_all(b"new\r\n")
    }, r)
}

fn system_folder(b: &[u16], n: usize) -> Result<PathBuf, String> {
    let missing = || "無法取得 Windows 系統目錄".to_string();
    if n == 0 || n >= b.len() || b[..n].contains(&0) {
        return Err(missing());
    }
    let path = PathBuf::from(String::from_utf16(&b[..n]).map_err(|_| missing())?);
    if !path.is_absolute() || drive_letter(&path).is_none() {
        return Err(missing());
    }
    Ok(path)
}

fn system() -> Result<PathBuf, String> {
    let mut b = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(Some(&mut b)) } as usize;
    system_folder(&b, n)
}
fn hold_sample(path: &Path, original: files::Stamp) -> io::Result<crate::instance::local::Pinned> {
    // The local pin requires data access and denies deletion, including on
    // the parent directories, for the duration of the name-based ACL check.
    let held = crate::instance::local::pin(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: held owns the live file and info is writable for this call.
    unsafe { GetFileInformationByHandle(HANDLE(held.file().as_raw_handle()), &mut info) }?;
    if info.nNumberOfLinks != 1 || !same_file(original, files::Stamp::of(held.file())?) {
        return Err(io::Error::other("存檔量測檔案身分不符"));
    }
    Ok(held)
}

fn attributes(r: &mut Report, dir: &Path, samples: &mut Samples) -> Result<(), String> {
    r.head("存檔");
    let e = |e: std::io::Error| e.to_string();
    let p = dir.join(FILES[6]);
    continuing()?;
    samples.create(&p).and_then(|mut f| f.write_all("原始內容\r\n".as_bytes())).map_err(e)?;
    let original = samples.owned(&p).map_err(e)?.1;
    let hold = hold_sample(&p, original).map_err(e)?;
    // A permission of its own, so a save that lost it would show.
    let granted = Command::new(system()?.join("icacls.exe")).arg(hold.path())
        .args(["/grant", "*S-1-1-0:R"]).creation_flags(CREATE_NO_WINDOW.0).output();
    std::thread::sleep(Duration::from_millis(50));
    let look = |p: &Path| std::fs::metadata(p).map(|m| (m.creation_time(), m.file_attributes())).map_err(e);
    let (before, acl) = (look(&p)?, files::access_list(&p).ok());
    let own = granted.is_ok_and(|o| o.status.success()) && acl.as_deref().is_some_and(crate::key_timing::own_grant);
    r.fact("測試檔已有自己的存取權限", own);
    open(&p)?;
    wait("載入", LIMIT, |a| a.tab().buf.state == State::Ready)?;
    drop(hold);
    let expected = p.clone();
    let (id, token) = call(move |a| {
        let b = &a.tab().buf;
        if CONTROL.cancelled() || b.path.as_ref() != Some(&expected) || b.doc.dirty() || b.writing()
            || !b.stamp.is_some_and(|stamp| same_file(original, stamp))
        {
            return None;
        }
        let target = (a.id(), b.token);
        let before = MeasuredEdit::of(a.tab());
        a.push(Cmd::Insert("新增 ".into(), fastedit_core::EditKind::Single));
        let t = a.tab();
        if t.buf.doc.revision().checked_sub(before.revision) != Some(1) || t.view.pending_edits() {
            return None;
        }
        a.stats.measured = Some(MeasuredEdit::of(t));
        a.save(target.0, None, false);
        Some(target)
    })?.ok_or("存檔量測已中斷或檔案已變更")?;
    // Even on close, collect the stamp from the save already in flight.
    // Never adopt the path's current occupant or a different tab's file.
    let stamp = until("存檔", Instant::now() + LIMIT, |deadline| {
        let expected = p.clone();
        call_before("存檔", deadline, move |a| {
            let Some(i) = a.at(id) else { return Some(None) };
            let b = &a.tabs[i].buf;
            if b.token != token || b.path.as_ref() != Some(&expected) {
                return Some(None);
            }
            (!b.writing()).then_some(b.stamp.filter(|_| !b.doc.dirty()))
        })
    })?.ok_or("未能確認量測存檔結果")?;
    samples.owned(&p).map_err(e)?.1 = stamp;
    continuing()?;
    r.fact("內容正確", std::fs::read(&p).map_err(e)? == "新增 原始內容\r\n".as_bytes());
    r.fact("建立時間與屬性不變", look(&p)? == before);
    r.fact("存取權限不變", own && files::access_list(&p).ok() == acl);
    let entries = std::fs::read_dir(dir).map_err(e)?;
    let left = has_temporary(entries.map(|f| f.map(|entry| entry.file_name()))).map_err(e)?;
    r.fact("沒有留下暫存檔", !left);
    Ok(())
}

fn has_temporary(entries: impl IntoIterator<Item = io::Result<std::ffi::OsString>>) -> io::Result<bool> {
    let mut found = false;
    for name in entries {
        found |= name?.to_string_lossy().starts_with('~');
    }
    Ok(found)
}

// ---- Other editors ---------------------------------------------------------------------

fn title_matches(buffer: &[u16], count: i32, name: &str) -> bool {
    usize::try_from(count).ok().and_then(|n| buffer.get(..n))
        .is_some_and(|text| !text.is_empty() && String::from_utf16_lossy(text).contains(name))
}

/// Finds a visible window of process `pid` whose title contains `name`.
fn window_of(pid: u32, name: &str) -> Option<HWND> {
    struct Want<'a>(u32, &'a str, Option<HWND>);
    unsafe extern "system" fn each(h: HWND, l: LPARAM) -> BOOL {
        let w = unsafe { &mut *(l.0 as *mut Want) };
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == w.0 && unsafe { IsWindowVisible(h) }.as_bool() {
            let mut b = [0u16; 512];
            let n = unsafe { InternalGetWindowText(h, &mut b) };
            if title_matches(&b, n, w.1) {
                w.2 = Some(h);
                return false.into();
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
fn close_editor(c: &mut Child, hwnd: HWND, name: &str) -> Result<(), String> {
    if c.try_wait().map_err(|e| e.to_string())?.is_some() || window_of(c.id(), name) != Some(hwnd) {
        return Err("編輯器的視窗已變動，未要求關閉".into());
    }
    // SAFETY: the visible window still belongs to our child and shows the
    // requested document. WM_CLOSE lets the editor prompt for any changes.
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) }.map_err(|e| e.to_string())
}

/// Starts an editor with a file and waits until its window names the file and answers messages.
fn launch(exe: &Path, args: &[&str], file: &Path) -> Result<Launch, String> {
    continuing()?;
    let name = file.file_name().ok_or("沒有量測檔名")?.to_string_lossy();
    let t = Instant::now();
    let mut command = Command::new(exe);
    command.args(args).arg(file);
    let Spawned { child: mut c, created, returned, .. } = spawn(&mut command).map_err(|e| e.to_string())?;
    loop {
        continuing()?;
        let remaining = LIMIT.saturating_sub(t.elapsed());
        if remaining.is_zero() {
            return Err("超過 180 秒，編輯器已保留".into());
        }
        if c.try_wait().map_err(|e| e.to_string())?.is_some() {
            return Err("程式交給另一個已開啟的視窗，請先關閉後重測".into());
        }
        if let Some(h) = window_of(c.id(), &name) {
            let timeout = remaining.min(POLL).as_millis() as u32;
            let ok = unsafe { SendMessageTimeoutW(h, WM_NULL, WPARAM(0), LPARAM(0), SMTO_NORMAL, timeout, None) };
            if ok.0 != 0 && t.elapsed() <= LIMIT {
                let ms = t.elapsed().as_secs_f64() * 1e3;
                let settling = Instant::now();
                while settling.elapsed() < Duration::from_millis(1500) {
                    continuing()?;
                    std::thread::sleep(POLL.min(Duration::from_millis(1500).saturating_sub(settling.elapsed())));
                }
                continuing()?;
                let used = usage(HANDLE(c.as_raw_handle()));
                close_editor(&mut c, h, &name)?;
                reap_with(&mut c, Duration::from_secs(10), ChildKind::Editor, &CONTROL)?;
                return Ok(Launch {
                    ms,
                    mb: used?.working,
                    created: created.ok_or("未記錄行程建立時間")?,
                    returned: returned.ok_or("未記錄建立行程的呼叫返回時間")?,
                });
            }
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}
/// VerQueryValueW returns an address inside the caller's byte buffer.
/// Use only its offset, never a reference to a possibly unaligned struct.
fn fixed_version(bytes: &[u8], value: *const std::ffi::c_void, len: u32) -> Option<String> {
    use std::mem::offset_of;
    if value.is_null() || (len as usize) < size_of::<VS_FIXEDFILEINFO>() {
        return None;
    }
    let start = value.addr().checked_sub(bytes.as_ptr().addr())?;
    let info = bytes.get(start..)?.get(..len as usize)?;
    let field = |at: usize| Some(u32::from_le_bytes(info.get(at..)?.get(..4)?.try_into().ok()?));
    if field(offset_of!(VS_FIXEDFILEINFO, dwSignature))? != VS_FFI_SIGNATURE as u32 {
        return None;
    }
    let m = field(offset_of!(VS_FIXEDFILEINFO, dwFileVersionMS))?;
    let l = field(offset_of!(VS_FIXEDFILEINFO, dwFileVersionLS))?;
    Some(format!("{}.{}.{}.{}", m >> 16, m & 0xFFFF, l >> 16, l & 0xFFFF))
}

fn version(p: &Path) -> String {
    let w = wide(p);
    // SAFETY: w stays terminated and live. The APIs write at most n bytes
    // into b and return a pointer and length, validated separately below.
    let n = unsafe { GetFileVersionInfoSizeW(PCWSTR(w.as_ptr()), None) };
    let mut b = vec![0u8; n as usize];
    let (mut v, mut len) = (std::ptr::null_mut(), 0);
    if n == 0
        || unsafe { GetFileVersionInfoW(PCWSTR(w.as_ptr()), None, n, b.as_mut_ptr() as _) }.is_err()
        || !unsafe { VerQueryValueW(b.as_ptr() as _, windows::core::w!("\\"), &mut v, &mut len) }.as_bool()
    {
        return "版本不明".into();
    }
    fixed_version(&b, v, len).unwrap_or_else(|| "版本不明".into())
}
fn compare(p: &Plan, r: &mut Report, small: &Path, big: &Path) -> Result<(), String> {
    continuing()?;
    r.head("與其他編輯器比較");
    r.line("量法相同：從啟動程式，到視窗標題出現檔名且能回應為止；各 3 次取中位數。");
    r.line("但那一刻各程式載入的範圍不同（FastEdit 先顯示第一頁，其餘在背景讀），數字只供參考。");
    let size = std::fs::metadata(big).map_or(0, |m| m.len());
    let Ok(own) = std::env::current_exe() else {
        r.fact("可辨識量測程式位置", false);
        return continuing();
    };
    let mut editors = vec![("FastEdit".to_string(), own, vec![])];
    editors.extend(p.editors.iter().cloned());
    for (name, exe, args) in editors {
        continuing()?;
        let v = if name == "FastEdit" { env!("FAST_VERSION").into() } else { version(&exe) };
        r.line(&format!("{name} {v}"));
        for (what, file) in [("小檔案".to_string(), small), (crate::text::size(size), big)] {
            comparison(&CONTROL, r, &name, &what, || launch(&exe, &args, file))?;
        }
    }
    if p.editors.is_empty() {
        r.line("（沒有找到 Notepad++ 或 UltraEdit）");
    }
    continuing()
}

fn comparison(
    control: &Control, r: &mut Report, name: &str, what: &str, mut sample: impl FnMut() -> Result<Launch, String>,
) -> Result<(), String> {
    let mut all = vec![];
    for _ in 0..3 {
        control.continuing()?;
        let taken = sample();
        control.continuing()?;
        match taken {
            Ok(l) => all.push(l),
            Err(e) => {
                r.line(&format!("    {what}：未能量測，{e}"));
                if name == "FastEdit" {
                    r.bad += 1;
                } else {
                    r.unmeasured.push(format!("{name} {what}"));
                }
                return Ok(());
            }
        }
    }
    let mid = |f: fn(&Launch) -> f64| median(all.iter().map(f).collect());
    let ms = mid(|l| l.ms);
    r.line(&format!("    {what}：{ms:.0} 毫秒，記憶體 {:.0} MiB", mid(|l| l.mb)));
    r.line(&format!(
        "    {what}分段：呼叫前到行程建立 {:.1} 毫秒，到呼叫返回 {:.1} 毫秒，總時間 {ms:.0} 毫秒",
        mid(|l| l.created),
        mid(|l| l.returned)
    ));
    Ok(())
}

fn machine(r: &mut Report) {
    let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    let _ = unsafe { GlobalMemoryStatusEx(&mut m) };
    r.line(&format!("FastEdit {} 量測結果", env!("FAST_VERSION")));
    r.line(&format!(
        "電腦：{}，{} 執行緒，記憶體 {:.0} GiB",
        std::env::var("PROCESSOR_IDENTIFIER").unwrap_or_default(),
        std::thread::available_parallelism().map_or(0, |n| n.get()),
        m.ullTotalPhys as f64 / 1073741824.0
    ));
    let model = std::env::var("FASTEDIT_BENCH_PROCESSOR").ok()
        .filter(|s| !s.trim().is_empty() && s.len() <= 160 && s.bytes().all(|b| b == b' ' || b.is_ascii_graphic()));
    r.line(&format!("處理器型號：{}", model.as_deref().unwrap_or("未取得")));
    r.line("「畫面」的時間都算到繪圖指令完成為止，不含桌面合成與螢幕更新。");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_info_uses_only_complete_fields_inside_the_returned_buffer() {
        const SIZE: usize = size_of::<VS_FIXEDFILEINFO>();
        #[repr(align(4))]
        struct Aligned([u8; SIZE + 1]);
        for start in [0, 1] {
            let mut buffer = Aligned([0; SIZE + 1]);
            let info = &mut buffer.0[start..start + SIZE];
            info[..4].copy_from_slice(&(VS_FFI_SIGNATURE as u32).to_le_bytes());
            info[8..12].copy_from_slice(&0x1234_5678u32.to_le_bytes());
            info[12..16].copy_from_slice(&0xFFFF_0001u32.to_le_bytes());
            let p = info.as_ptr().cast();
            let n = SIZE as u32;
            assert_eq!(fixed_version(info, p, n).as_deref(), Some("4660.22136.65535.1"));
            assert_eq!(fixed_version(info, std::ptr::null(), n), None);
            assert_eq!(fixed_version(&info[1..], p, n), None);
            assert_eq!(fixed_version(info, info[SIZE..].as_ptr().cast(), n), None);
            assert_eq!(fixed_version(info, p, n - 1), None);
            assert_eq!(fixed_version(info, p, n + 1), None);
            assert_eq!(fixed_version(info, p, u32::MAX), None);
            assert_eq!(fixed_version(&info[..SIZE - 1], p, n), None);
            info[0] ^= 1;
            assert_eq!(fixed_version(info, p, n), None);
        }
    }

    #[test]
    fn editor_version_handles_missing_and_present_resources() {
        let exe = std::env::current_exe().unwrap();
        assert_eq!(version(&exe.join("missing.exe")), "版本不明");
        let numeric = |v: &str| v.split('.').count() == 4 && v.split('.').all(|s| s.parse::<u16>().is_ok());
        let own = version(&exe);
        assert!(own == "版本不明" || numeric(&own));
        assert!(numeric(&version(&system().unwrap().join("kernel32.dll"))));
    }

    #[test]
    fn a_late_success_or_an_undispatched_window_never_completes_a_measurement() {
        let _one = crate::window::posted_alone();
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let late = until("檢查", Instant::now() + Duration::from_millis(10), |deadline| {
            std::thread::sleep(deadline.saturating_duration_since(Instant::now()) + Duration::from_millis(2));
            Ok(Some(1))
        });
        assert_eq!(late.unwrap_err(), "等候「檢查」逾時");
        // Keep the window queue alive but deliberately withhold its dispatcher.
        let (tx, rx) = channel();
        let task = std::thread::spawn(move || {
            let result = measure_with_limit(|app| {
                app.quit = true;
                Ok(())
            }, |_, _| true, Duration::from_millis(50));
            let _ = tx.send(result);
        });
        let result = rx.recv_timeout(Duration::from_secs(3));
        post(|app| app.stats.shown = Some(Instant::now()));
        crate::window::run_posted(&mut a, |app| app.stats.shown.is_some());
        task.join().unwrap();
        assert_eq!(result.unwrap().unwrap_err(), "等候「畫面」逾時");
        assert!(!a.quit);
    }

    #[test]
    fn a_partial_directory_listing_is_not_a_successful_cleanup() {
        let failed = || Err(io::Error::from(io::ErrorKind::PermissionDenied));
        assert!(!has_temporary([Ok("main.txt".into())]).unwrap());
        assert!(has_temporary([Ok("~other".into())]).unwrap());
        for name in ["main.txt", "~other"] {
            let result = has_temporary([Ok(name.into()), failed()]);
            assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        }
    }

    #[test]
    fn failed_actions_and_timeouts_release_the_pending_frame() {
        let _one = crate::window::posted_alone();
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        for rejected in [true, false] {
            a.stats.shown = Some(Instant::now());
            let worker = std::thread::spawn(move || {
                measure_with_limit(move |_| if rejected { Err("rejected".into()) } else { Ok(()) }, |_, _| false, Duration::from_secs(1))
            });
            crate::window::run_posted(&mut a, |a| worker.is_finished() && a.stats.want.is_none());
            let error = worker.join().unwrap().unwrap_err();
            assert_eq!(error, if rejected { "rejected" } else { "等候「畫面」逾時" });
            assert!(a.stats.want.is_none() && a.stats.shown.is_none());
        }
    }

    #[test]
    fn a_window_title_requires_an_in_bounds_length() {
        let text: Vec<_> = "file.txt - editor".encode_utf16().collect();
        for len in [-1, 0, 7, text.len() as i32 + 1, i32::MAX] {
            assert!(!title_matches(&text, len, "file.txt"));
        }
        assert!(title_matches(&text, 8, "file.txt"));
        assert!(title_matches(&text, text.len() as i32, "editor"));
    }

    #[test]
    fn driven_exit_only_clears_the_verified_sample_and_preserves_late_input() {
        let path = Path::new("driven.txt");
        for change in ["verified", "other bytes", "unverified", "extra", "saving", "token", "path", "tab", "opening failed"] {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.tab_mut().buf.path = Some(path.to_owned());
            assert!(driven_target(&a, path));
            let before = MeasuredEdit::of(a.tab());
            a.tab_mut().buf.doc.edit(0, 0, b"a", 0, fastedit_core::EditKind::Typing);
            a.tab_mut().buf.doc.edit(1, 1, "中".as_bytes(), 1, fastedit_core::EditKind::Typing);
            assert!(!driven_target(&a, path));
            let expected = if change == "other bytes" { "a文" } else { "a中" };
            let verified = checked_keys(before, MeasuredEdit::of(a.tab()), 2, a.tab().buf.doc.snapshot(), 0, 0, expected.as_bytes());
            assert_eq!(verified.is_ok(), change != "other bytes");
            if change != "unverified" {
                a.stats.measured = verified.ok();
            }
            match change {
                "extra" => { a.tab_mut().buf.doc.edit(4, 4, b"!", 4, fastedit_core::EditKind::Single); }
                "saving" => a.tab_mut().buf.pretend_writing(None),
                "token" => a.tab_mut().buf.token += 1,
                "path" => a.tab_mut().buf.path = Some("changed.txt".into()),
                "tab" => a.new_tab(),
                _ => {}
            }
            finish_driven(&mut a, path, change == "opening failed");
            assert_eq!(a.quit, change == "verified", "{change}");
            assert!(a.stats.measured.is_none());
            if change == "verified" {
                assert!(a.tab().buf.is_blank() && !a.unsaved());
            } else {
                let snap = a.tabs[0].buf.doc.snapshot();
                let text = if change == "extra" { "a中!" } else { "a中" };
                assert_eq!(snap.read(0, snap.len(), fastedit_core::Access::Cached).as_deref(), Some(text.as_bytes()), "{change}");
            }
        }
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        finish_driven(&mut a, path, true);
        assert!(a.quit);
    }

    fn driven_sample() -> (App, DrivenInput) {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let path = PathBuf::from("driven.txt");
        let t = a.tab_mut();
        t.buf.path = Some(path.clone());
        t.buf.source = fastedit_core::Source::from_bytes(b"<>".to_vec(), Enc::Utf8);
        t.buf.doc = fastedit_core::Document::new(fastedit_core::Snapshot::from_source(t.buf.source.clone(), Enc::Utf8));
        (t.view.anchor, t.view.caret) = (1, 1);
        let input = DrivenInput::start(&mut a, path).unwrap();
        (a, input)
    }

    #[test]
    fn only_the_requested_frame_supplies_the_key_counters() {
        use crate::process_usage::Submission;
        let (mut a, _) = driven_sample();
        a.stats.draw_key = Some(DrawKey::default());
        a.stats.want = Some(|_, visible| visible);
        let submit = |ms, error| Submission {
            target: "軟體", elapsed: Duration::from_millis(ms),
            released: Duration::ZERO, trimmed: Duration::ZERO, error,
        }.record();
        Submission::clear();
        submit(1, None);
        frame(&mut a, Instant::now(), false);
        assert!(a.stats.draw_key.unwrap().end_draw.is_none());
        assert!(Submission::take_matched().is_none());

        Submission::clear();
        submit(2, Some(-1));
        assert_eq!(Submission::last_draw(), None);
        submit(3, None);
        let shown = Instant::now();
        frame(&mut a, shown, true);
        assert_eq!(Submission::take_matched(), Some(shown));
        submit(4, None);
        frame(&mut a, Instant::now(), true);
        assert_eq!(a.stats.draw_key.unwrap().end_draw, Some(Duration::from_millis(3)));
        Submission::clear();
        assert_eq!(Submission::last_draw(), None);
    }

    #[test]
    fn draw_timeout_recovers_executed_keys_but_never_unrelated_edits() {
        let _one = crate::window::posted_alone();
        for change in ["none", "extra", "selection", "token", "path"] {
            let (mut a, input) = driven_sample();
            let worker = std::thread::spawn(move || draw_keys(input, Duration::from_secs(1)));
            crate::window::run_posted(&mut a, |a| a.tab().buf.doc.dirty() || worker.is_finished());
            // Acknowledge only the first key's frame. The second insert still runs.
            a.stats.shown = Some(Instant::now());
            crate::window::run_posted(&mut a, |a| a.tab().buf.doc.revision() == 2 || worker.is_finished());
            assert_eq!(a.tab().view.caret, 5);
            match change {
                "extra" => a.push(Cmd::Insert("!".into(), fastedit_core::EditKind::Typing)),
                "selection" => a.tab_mut().view.anchor = 1,
                "token" => a.tab_mut().buf.token += 1,
                "path" => a.tab_mut().buf.path = Some("changed.txt".into()),
                _ => {}
            }
            crate::window::run_posted(&mut a, |_| worker.is_finished());
            assert_eq!(worker.join().unwrap().unwrap_err(), "等候「畫面」逾時");
            assert!(a.stats.want.is_none());
            assert_eq!(a.stats.measured.is_some(), change == "none", "{change}");
            finish_driven(&mut a, Path::new("driven.txt"), false);
            assert_eq!(a.quit, change == "none", "{change}");
            if a.quit {
                assert!(a.tab().buf.is_blank() && !a.unsaved());
            } else {
                let s = a.tab().buf.doc.snapshot();
                let kept = if change == "extra" { "<a中!>" } else { "<a中>" };
                assert_eq!(s.read(0, s.len(), fastedit_core::Access::Cached).as_deref(), Some(kept.as_bytes()));
            }
        }
    }

    #[test]
    fn a_rejected_draw_action_is_not_counted_as_an_executed_key() {
        let _one = crate::window::posted_alone();
        let (mut a, input) = driven_sample();
        let worker = std::thread::spawn(move || draw_keys(input, Duration::from_secs(1)));
        crate::window::run_posted(&mut a, |a| a.tab().buf.doc.dirty() || worker.is_finished());
        a.stats.shown = Some(Instant::now());
        a.tab_mut().buf.read_only = true;
        crate::window::run_posted(&mut a, |_| worker.is_finished());
        assert_eq!(worker.join().unwrap().unwrap_err(), "大視窗未能輸入測試按鍵");
        assert_eq!(a.stats.measured.unwrap().revision, 1);
        finish_driven(&mut a, Path::new("driven.txt"), false);
        assert!(a.quit && a.tab().buf.is_blank());
    }

    #[test]
    fn switch_cancellation_drains_queued_keys_and_keeps_the_original_failure() {
        let _one = crate::window::posted_alone();
        for (cancel, interference) in [(true, false), (true, true), (false, false), (false, true)] {
            let (mut a, input) = driven_sample();
            let worker = std::thread::spawn(move || {
                let control = Control::new();
                let _active = control.begin().unwrap();
                switch_keys(input, |index| {
                    let c = match index {
                        0 => 'a',
                        1 => return Ok(None), // wheel
                        2 => '中',
                        _ => panic!("sent input after cancellation"),
                    };
                    call(move |a| {
                        let actual = if interference && c == 'a' { 'b' } else { c };
                        a.tab_mut().view.queue.push_back(Cmd::Insert(actual.into(), fastedit_core::EditKind::Typing));
                    })?;
                    Ok(Some(c))
                }, |send| {
                    for _ in 0..3 {
                        send()?;
                    }
                    let result = if cancel {
                        assert!(control.defer_close());
                        after_switch(&control, send)
                    } else {
                        Ok(())
                    };
                    // Keep both keys queued until the input phase has ended.
                    call(|a| a.stats.shown = Some(Instant::now()))?;
                    result
                })
            });
            crate::window::run_posted(&mut a, |a| a.stats.shown.is_some() || worker.is_finished());
            assert!(a.tab().view.pending() == 2 && a.stats.measured.is_none());
            a.pump();
            crate::window::run_posted(&mut a, |_| worker.is_finished());
            let expected = match (cancel, interference) {
                (true, _) => Err("已要求關閉量測視窗".into()),
                (false, true) => Err("輸入測試未完成或內容不符".into()),
                (false, false) => Ok(()),
            };
            assert_eq!(worker.join().unwrap(), expected);
            assert_eq!(a.stats.measured.is_some(), !interference);
            finish_driven(&mut a, Path::new("driven.txt"), false);
            assert_eq!(a.quit, !interference);
            if interference {
                let s = a.tab().buf.doc.snapshot();
                assert_eq!(s.read(0, s.len(), fastedit_core::Access::Cached).unwrap(), "<b中>".as_bytes());
            } else {
                assert!(a.tab().buf.is_blank() && !a.unsaved());
            }
        }
    }

    #[test]
    fn driven_input_waits_for_delivery_and_expired_checks_cannot_adopt_late_edits() {
        let _one = crate::window::posted_alone();
        let (mut a, mut input) = driven_sample();
        input.expected.push('a');
        assert!(input.check(&a).unwrap().is_none());
        a.tab_mut().view.queue.push_back(Cmd::Insert("a".into(), fastedit_core::EditKind::Typing));
        assert!(input.check(&a).unwrap().is_none());
        let worker = std::thread::spawn(move || input.drain(Duration::ZERO));
        assert!(worker.join().unwrap().is_err());
        a.pump();
        post(|a| a.quit = true);
        crate::window::run_posted(&mut a, |a| a.quit);
        assert!(a.stats.measured.is_none());
        finish_driven(&mut a, Path::new("driven.txt"), false);
        assert!(!a.quit && a.unsaved());
    }

    #[test]
    fn close_cancels_search_and_only_a_new_run_resets_its_signal() {
        let control = Control::new();
        let run = control.begin().unwrap();
        let source = fastedit_core::Source::from_bytes(b"abcabc".to_vec(), Enc::Utf8);
        let snap = fastedit_core::Snapshot::from_source(source, Enc::Utf8);
        let query = fastedit_core::search::Query::new("abc", snap.enc, true).unwrap();
        let count = || query.count(&snap, 2, &control.cancel_search).unwrap();
        assert_eq!(count(), Some(2));
        assert!(control.defer_close());
        assert_eq!(count(), None);
        assert!(control.begin().is_none());
        assert_eq!(count(), None);
        drop(run);
        let _fresh = control.begin().unwrap();
        assert_eq!(count(), Some(2));
    }

    #[test]
    fn interrupted_typing_releases_only_an_exact_synthetic_edit() {
        for change in ["timeout", "extra", "wrong bytes", "wrong count", "other file"] {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            let path = PathBuf::from("sample.txt");
            a.tab_mut().buf.path = Some(path.clone());
            let before = MeasuredEdit::of(a.tab());
            a.tab_mut().buf.doc.edit(0, 0, b"a", 0, fastedit_core::EditKind::Single);
            let expected = if change == "wrong bytes" { b"b" } else { b"a" };
            let count = if change == "wrong count" { 2 } else { 1 };
            let after = MeasuredEdit::of(a.tab());
            a.stats.measured = checked_keys(before, after, count, a.tab().buf.doc.snapshot(), 0, 0, expected).ok();
            if change == "extra" {
                a.tab_mut().buf.doc.edit(1, 1, b"b", 0, fastedit_core::EditKind::Single);
            }
            if change == "other file" {
                a.tab_mut().buf.path = Some("other.txt".into());
            }
            assert_eq!(finish_sample(&mut a, &[path]), change == "timeout", "{change}");
            assert_eq!(a.unsaved(), change != "timeout", "{change}");
        }
    }

    #[test]
    fn interrupted_keys_wait_for_the_posted_crlf_and_never_discard_a_later_edit() {
        let _one = crate::window::posted_alone();
        for extra in [false, true] {
            let (mut a, mut input) = driven_sample();
            let path = input.file.clone();
            let before = input.before;
            a.stats.typing = Some(KeyFrames::new((before.tab, before.token), before.revision));
            input.expected = "a\r\n".into();
            a.push(Cmd::Insert("a".into(), fastedit_core::EditKind::Typing));
            assert!(input.check(&a).unwrap().is_none());
            let worker = std::thread::spawn(move || {
                finish_interrupted_keys(input, "已取消".into(), Duration::from_secs(5))
            });
            a.push(Cmd::Insert("\r\n".into(), fastedit_core::EditKind::Single));
            crate::window::run_posted(&mut a, |a| a.stats.typing.is_none() && worker.is_finished());
            assert_eq!(worker.join().unwrap(), "已取消");
            assert!(a.stats.measured.is_some());
            if extra {
                a.push(Cmd::Insert("!".into(), fastedit_core::EditKind::Typing));
            }
            assert_eq!(finish_sample(&mut a, &[path]), !extra);
            assert_eq!(a.unsaved(), extra);
        }
    }

    #[test]
    fn a_drain_timeout_keeps_the_document_even_before_the_first_key_arrives() {
        let _one = crate::window::posted_alone();
        let (mut a, mut input) = driven_sample();
        let path = input.file.clone();
        let before = input.before;
        a.stats.typing = Some(KeyFrames::new((before.tab, before.token), before.revision));
        input.expected.push('a');
        let error = finish_interrupted_keys(input, "中斷".into(), Duration::ZERO);
        assert!(error.contains("中斷") && error.contains("已保留"));
        assert!(!finish_sample(&mut a, std::slice::from_ref(&path)));
        assert_eq!(a.tab().file(), Some(&path));
        post(|a| a.quit = true);
        crate::window::run_posted(&mut a, |a| a.quit);
        assert!(a.stats.measured.is_none() && a.stats.typing.is_none());
    }

    #[test]
    fn a_cancelled_comparison_stops_without_counting_an_unavailable_editor() {
        let control = Control::new();
        let _run = control.begin().unwrap();
        let mut r = Report::default();
        let mut calls = 0;
        let result = comparison(&control, &mut r, "Other", "big", || {
            calls += 1;
            assert!(control.defer_close());
            Err("cancel".into())
        });
        assert_eq!(result, control.continuing());
        assert!(result.is_err() && r.unmeasured.is_empty() && r.bad == 0);
        assert!(comparison(&control, &mut r, "FastEdit", "small", || panic!()).is_err());
        assert_eq!(calls, 1);
    }

    #[test]
    fn automatic_exit_matches_the_footer_and_does_not_clear_an_earlier_failure() {
        for (auto, bad, prior) in [(true, 2, false), (true, 0, true), (true, 0, false), (false, 2, false)] {
            let failed = AtomicBool::new(prior);
            let mut r = Report { bad, unmeasured: vec!["沒有裝置".into()], ..Report::default() };
            r.finish(auto, &failed);
            assert!(r.text.ends_with(&format!("未達標或未完成的項目：{bad}\r\n")));
            assert_eq!(failed.load(Ordering::Acquire), prior || (auto && bad != 0));
        }
    }

    #[test]
    fn a_failed_manual_report_is_visible_even_when_closing() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        finish_report(&mut a, true, false, true, Err(io::Error::other("disk")));
        assert!(a.modals.iter().any(|m| matches!(&m.ask, crate::app::Ask::Error(t) if t.contains("disk"))));
    }

    #[test]
    fn report_both_resize_errors_and_leave_an_unidentified_directory_alone() {
        let error = after_resize(Err("resize".into()), Err("restore".into())).unwrap_err();
        assert!(error.contains("resize") && error.contains("restore"));
        assert!(after_resize(Ok(()), Err("restore".into())).is_err());
        assert_eq!(after_resize(Err("measure".into()), Ok(())), Err("measure".into()));
        let area = crate::session::tests::Area::new();
        let path = area.0.join(FOLDER);
        let error = SampleDir::create_with(&path, |_| Err(io::Error::other("identify"))).err().unwrap();
        assert!(error.to_string().contains(FOLDER) && error.to_string().contains("identify"));
        assert!(path.is_dir());
    }

    #[test]
    fn comparisons_count_failures_and_take_the_median_for_memory_too() {
        let mut r = Report::default();
        comparison(&Control::new(), &mut r, "FastEdit", "small", || Err("failure".into())).unwrap();
        comparison(&Control::new(), &mut r, "Other", "big", || Err("unavailable".into())).unwrap();
        assert_eq!(r.bad, 1);
        assert_eq!(r.unmeasured.len(), 1);
        assert!(r.unmeasured[0].contains("Other") && r.unmeasured[0].contains("big"));
        let mut memory = [11.0, 3.0, 101.0].into_iter();
        comparison(&Control::new(), &mut r, "FastEdit", "file", || Ok(Launch {
            ms: 1.0, mb: memory.next().unwrap(), created: 0.2, returned: 0.3,
        })).unwrap();
        assert!(r.text.contains("記憶體 11 MiB"));
        assert!(memory.next().is_none());
    }

    #[test]
    fn automated_scales_respect_network_and_capacity_limits() {
        assert_eq!(scale_for(true, &[]).unwrap(), 0.1);
        assert_eq!(scale_for(false, &[]).unwrap(), 1.0);
        assert_eq!(scale_for(true, &["0.01".into()]).unwrap(), 0.01);
        assert!(scale_for(true, &["1".into()]).is_err());
        assert!(scale_for(false, &["1".into(), "0.1".into()]).is_err());
        for s in ["", "0", "-1", "0.001", "2", "NaN", "inf", "typo"] {
            assert!(scale_for(false, &[s.into()]).is_err(), "{s}");
        }
        assert!(!enough_space(8_000_000_000, 1.0, false));
        assert!(enough_space(8 << 30, 1.0, false));
        assert!(!enough_space(100 << 20, 0.01, false)); // 100 fixed-size memory samples
        assert!(enough_space(1 << 30, 0.1, true));
    }

    #[test]
    fn acl_sample_hold_denies_renames_and_deletion_but_allows_opening() {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("acl.txt");
        let mut samples = Samples::default();
        samples.create(&path).unwrap().write_all(b"sample").unwrap();
        let stamp = samples.owned(&path).unwrap().1;
        let hold = hold_sample(&path, stamp).unwrap();
        assert_eq!(std::fs::rename(&path, dir.0.join("moved")).unwrap_err().raw_os_error(), Some(32));
        assert_eq!(std::fs::remove_file(&path).unwrap_err().raw_os_error(), Some(32));
        assert!(files::open(&path, std::sync::Arc::new(|| {})).is_ok());
        drop(hold);
        std::fs::rename(&path, dir.0.join("moved")).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        assert!(hold_sample(&path, stamp).is_err());
    }

    #[test]
    fn clearing_synthetic_edits_requires_the_exact_measured_revision() {
        let mut t = crate::tab::Tab::new();
        assert!(can_clear(&t, None));
        t.buf.doc.edit(0, 0, b"sample", 0, fastedit_core::EditKind::Single);
        let verified = Some(MeasuredEdit { tab: t.id, token: t.buf.token, revision: t.buf.doc.revision() });
        assert!(!can_clear(&t, None));
        assert!(can_clear(&t, verified));
        t.buf.pretend_writing(None);
        assert!(!can_clear(&t, verified));
        t.buf.pretend_idle();
        let mut other = crate::tab::Tab::new();
        other.buf.doc.edit(0, 0, b"draft", 0, fastedit_core::EditKind::Single);
        assert!(!can_clear(&other, verified));
        t.buf.token += 1;
        assert!(!can_clear(&t, verified));
        t.buf.token -= 1;
        t.buf.doc.edit(0, 0, b"edit", 0, fastedit_core::EditKind::Single);
        assert!(!can_clear(&t, verified));
    }

    #[test]
    fn drive_roots_handle_extended_paths_and_unicode() {
        assert_eq!(drive_letter(Path::new(r"C:\資料")), Some(b'C'));
        assert_eq!(drive_letter(Path::new(r"\\?\C:\資料")), Some(b'C'));
        assert_eq!(drive_letter(Path::new(r"\\server\share\file")), None);
        assert_eq!(drive_letter(Path::new(r"\\?\UNC\server\share\file")), None);
        let here = drive_letter(&std::env::current_dir().unwrap());
        for short in [".", "a", "測試", r".\測試"] {
            assert_eq!(drive_letter(Path::new(short)), here);
        }
    }

    #[test]
    fn a_missing_or_short_system_directory_never_falls_back_to_search() {
        let path = wide(r"C:\Windows\System32");
        assert_eq!(system_folder(&path, path.len() - 1).unwrap(), Path::new(r"C:\Windows\System32"));
        for n in [0, path.len(), path.len() + 1] {
            assert!(system_folder(&path, n).is_err());
        }
        assert!(system_folder(&wide("dir"), 3).is_err());
        assert!(system_folder(&[0xd800, 0], 1).is_err());
    }

    #[test]
    fn reports_never_replace_an_existing_result_or_open_it_on_error() {
        let work = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
        std::fs::create_dir_all(&work).unwrap();
        let p = work.join(format!("report-{}.txt", files::unique()));
        write_new(&p, b"first").unwrap();
        assert!(write_new(&p, b"other").is_err());
        assert_eq!(std::fs::read(&p).unwrap(), b"first");
        std::fs::remove_file(&p).unwrap();
    }

    #[test]
    fn interactive_reports_retry_collisions_but_automation_keeps_its_pid_contract() {
        let work = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
        std::fs::create_dir_all(&work).unwrap();
        let dir = work.join(format!("reports-{}", files::unique()));
        std::fs::create_dir(&dir).unwrap();
        let first = save_report(&dir, b"original", true).unwrap();
        assert_eq!(first, dir.join(format!("FastEdit-量測結果-{}.txt", std::process::id())));
        let failed = AtomicBool::new(false);
        assert!(automated_output(&failed, save_report(&dir, b"automated", true)).is_err());
        assert!(failed.load(Ordering::Acquire));
        let later = save_report(&dir, b"interactive", false).unwrap();
        assert_ne!(first, later);
        assert_eq!(std::fs::read(&first).unwrap(), b"original");
        assert_eq!(std::fs::read(&later).unwrap(), b"interactive");
        std::fs::remove_file(first).unwrap();
        std::fs::remove_file(later).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    fn waiting_probe() -> Child {
        use std::process::Stdio;
        // Isolated console fixture blocked on its own pipe, never a real editor.
        Command::new(system().unwrap().join("cmd.exe"))
            .args(["/d", "/q", "/c", "set /p reply="]).creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
    }

    #[test]
    fn cancelled_wait_reaps_only_a_noninteractive_child() {
        for probe in [true, false] {
            let control = Control::new();
            let _run = control.begin().unwrap();
            let mut c = waiting_probe();
            let start = Instant::now();
            let result = std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(75));
                    control.defer_close();
                });
                let kind = if probe { ChildKind::Probe } else { ChildKind::Editor };
                reap_with(&mut c, Duration::from_secs(15), kind, &control)
            });
            let elapsed = start.elapsed();
            let exited = c.try_wait().unwrap().is_some();
            drop(c.stdin.take());
            if !exited {
                // Always release the test fixture, even on a failed assertion.
                let _ = reap_with(&mut c, Duration::from_secs(2), ChildKind::Probe, &Control::new());
            }
            assert_eq!(exited, probe);
            assert!(result.unwrap_err().contains("已要求關閉"));
            assert!(elapsed < Duration::from_secs(5), "{elapsed:?}");
        }
    }

    #[test]
    fn child_wait_reports_early_exit_and_timeout() {
        for code in [0, 7] {
            let mut c = Command::new(system().unwrap().join("cmd.exe"))
                .args(["/d", "/c", &format!("exit {code}")]).creation_flags(CREATE_NO_WINDOW.0).spawn().unwrap();
            let result = reap_with(&mut c, CHILD_LIMIT, ChildKind::Probe, &Control::new());
            assert_eq!(result.is_ok(), code == 0);
        }
        let mut c = waiting_probe();
        let result = reap_with(&mut c, Duration::ZERO, ChildKind::Probe, &Control::new());
        assert!(result.unwrap_err().contains("超過"));
        assert!(c.try_wait().unwrap().is_some());
    }

    #[test]
    fn a_failed_child_that_wrote_to_the_inherited_handle_leaves_no_output() {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("inherited.txt");
        let out = new_output(&path).unwrap();
        let mut c = Command::new(system().unwrap().join("cmd.exe"))
            .args(["/d", "/c", "echo result & exit 7"]).creation_flags(CREATE_NO_WINDOW.0)
            .stdout(out.try_clone().unwrap()).spawn().unwrap();
        let ended = reap_with(&mut c, CHILD_LIMIT, ChildKind::Probe, &Control::new());
        assert!(ended.is_err() && out.metadata().unwrap().len() > 0);
        assert_eq!(finish_output(out, c.id(), ended.clone()).unwrap_err(), ended.unwrap_err());
        assert!(!path.exists());
    }

    #[test]
    fn owned_child_output_is_released_on_error_without_accepting_the_result() {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("output.txt");
        let other = dir.0.join("other.txt");
        let pid = std::process::id();
        write_child(&other, "0\nunrelated").unwrap();
        let before = std::fs::read(&other).unwrap();
        assert!(new_output(&other).is_err());
        for (written, outcome) in [(true, Err("nonzero".to_string())), (false, Err("timeout".into())), (true, Ok(()))] {
            let mut f = new_output(&path).unwrap();
            if written {
                assert!(write_report_stream(&mut f, "wrong", b"unrelated").is_err());
                let token = output_id(&f).unwrap();
                write_report_stream(&mut f, &token, format!("0\nmeasured\r\nFastEdit\t{pid}\r\n").as_bytes()).unwrap();
            }
            assert!(std::fs::rename(&path, dir.0.join("moved")).is_err());
            assert!(write_new(&path, b"replacement").is_err());
            let result = finish_output(f, pid, outcome.clone());
            assert_eq!(result, outcome.map(|_| "0\nmeasured".to_string()));
            assert!(!path.exists());
            assert_eq!(std::fs::read(&other).unwrap(), before);
        }
    }

    #[test]
    fn a_child_must_have_finished_its_own_report_before_we_consume_it() {
        // A standalone result is retained unless it passes the same parser.
        let child_report = |path: &Path, pid: u32| -> io::Result<String> {
            let mut f = OpenOptions::new().read(true).access_mode((FILE_GENERIC_READ | DELETE).0)
                .share_mode(0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path)?;
            let text = read_child_report(&mut f, pid)?;
            files::delete(&f)?;
            Ok(text)
        };
        let work = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
        std::fs::create_dir_all(&work).unwrap();
        let path = fresh_output(&work.join("child.txt")).unwrap();
        write_child(&path, "0\nmeasured").unwrap();
        let pid = std::process::id();
        assert!(child_report(&path, pid.wrapping_add(1)).is_err());
        assert!(path.is_file());
        assert_eq!(child_report(&path, pid).unwrap(), "0\nmeasured");
        assert!(!path.exists());
        write_new(&path, b"0\npartial").unwrap();
        assert!(child_report(&path, pid).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"0\npartial");
        std::fs::remove_file(path).unwrap();
        let path = fresh_output(&work.join("large.txt")).unwrap();
        write_child(&path, &"x".repeat(1 << 20)).unwrap();
        assert!(child_report(&path, pid).is_err());
        assert!(path.is_file());
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn cleanup_never_removes_a_collision_or_replacement_and_continues_after_a_failure() {
        let work = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.work");
        std::fs::create_dir_all(&work).unwrap();
        let dir = work.join(format!("measurement-{}", files::unique()));
        std::fs::create_dir(&dir).unwrap();
        let (collision, replaced, moved, ours) = (dir.join(FILES[0]), dir.join(FILES[1]), dir.join("moved"), dir.join(FILES[2]));
        let mut files = Samples::default();
        write_new(&collision, b"old").unwrap();
        assert!(files.create(&collision).is_err());
        files.create(&replaced).unwrap().write_all(b"original").unwrap();
        std::fs::rename(&replaced, &moved).unwrap();
        write_new(&replaced, b"new").unwrap();
        drop(files.create(&ours).unwrap());
        assert!(files.cleanup().is_err());
        assert!(!ours.exists());
        for (path, text) in [(collision, "old"), (replaced, "new"), (moved, "original")] {
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
            std::fs::remove_file(path).unwrap();
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn only_transient_cleanup_failures_are_retried() {
        let mut attempts = 0;
        let failed = retry_cleanup(|| {
            attempts += 1;
            Err(io::Error::other("identity mismatch"))
        });
        assert!(failed.is_err());
        assert_eq!(attempts, 1);
        let mut busy = true;
        retry_cleanup(|| {
            if std::mem::take(&mut busy) { Err(io::Error::from_raw_os_error(32)) } else { Ok(()) }
        }).unwrap();
        retry_cleanup(|| Err(io::ErrorKind::NotFound.into())).unwrap();
        assert_eq!(retry_cleanup(|| Err(io::Error::from_raw_os_error(53))).unwrap_err().raw_os_error(), Some(53));
        let mut busy = true;
        retry_cleanup(|| {
            if std::mem::take(&mut busy) { Err(io::Error::from_raw_os_error(145)) } else { Ok(()) }
        }).unwrap();
    }

    #[test]
    fn an_in_flight_save_can_finish_even_after_close_has_been_requested() {
        let control = Control::new();
        let _run = control.begin().unwrap();
        assert!(control.defer_close());
        let mut pending = true;
        let saved = until("save", Instant::now() + Duration::from_secs(1), |_| {
            assert!(control.cancelled());
            Ok((!std::mem::take(&mut pending)).then_some(42))
        });
        assert_eq!(saved, Ok(42));
        assert!(until::<()>("save", Instant::now(), |_| Ok(None)).is_err());
        assert!(until("save", Instant::now(), |_| Ok(Some(42))).is_err());
    }

    #[test]
    fn closing_requests_cancellation_but_allows_cleanup_before_quitting() {
        let control = Control::new();
        assert!(!control.defer_close());
        let run = control.begin().unwrap();
        assert!(control.begin().is_none());
        assert!(control.defer_close());
        assert!(control.defer_close());
        assert!(control.cancelled());
        assert!(control.begin().is_none());
        drop(run);
        assert!(!control.defer_close());
        let _another = control.begin().unwrap();
        assert!(!control.cancelled());
    }

    #[test]
    fn disconnected_window_is_an_error_not_a_panic() {
        let (tx, rx) = channel::<u32>();
        drop(tx);
        assert_eq!(reply(rx, "視窗", Instant::now() + LIMIT).unwrap_err(), "量測視窗已關閉");
    }

    #[test]
    fn an_older_notice_never_counts_as_a_zero_latency_event() {
        let now = Instant::now();
        let later = now + Duration::from_millis(50);
        assert_eq!(observed(now, None), None);
        assert_eq!(observed(later, Some(now)), None);
        assert_eq!(observed(now, Some(later)), Some(Duration::from_millis(50)));
    }

    #[test]
    fn missing_hardware_is_named_but_does_not_pass_the_required_draw() {
        let mut r = Report::default();
        assert!(hardware_draw(&mut r, true, None).is_ok());
        assert!(hardware_draw(&mut r, false, Some(0x8000_4005u32 as i32)).is_err());
        assert!(r.unmeasured.is_empty());
        let e = hardware_draw(&mut r, false, Some(0x887a_0004u32 as i32)).unwrap_err();
        assert!(e.contains("887A0004"));
        assert_eq!(r.unmeasured.len(), 1);
    }

    #[test]
    fn startup_rows_preserve_a_negative_interval_and_do_not_bridge_a_missing_mark() {
        let mut start = Start { created: 1.0, returned: 3.0, at: [None; boot::NAMES.len()], drawn_by: String::new() };
        start.at[0] = Some(0.5);
        start.at[2] = Some(4.0);
        start.at[3] = Some(5.0);
        assert_eq!(&start.rows()[2..6], &[Some((0.5, Some(-0.5))), None, Some((4.0, None)), Some((5.0, Some(1.0)))]);
        let mut r = Report::default();
        table(&mut r, &[("測試", &[start])]);
        assert!(r.text.contains("累計 4.0（本段 未記錄）"));
        assert_eq!(r.bad, boot::NAMES.len() - 3);
    }
}
