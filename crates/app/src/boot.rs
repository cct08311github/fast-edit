//! When each step of starting up happened, on the clock Windows stamps new processes with.
use crate::card::Card;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{FILETIME, HANDLE};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

/// The steps, in order. Each mark is taken when its step is done.
#[derive(Clone, Copy)]
pub enum At {
    Main,
    Ready,
    Window,
    Gfx,
    D2d,
    DWrite,
    Formats,
    Measured,
    Shown,
    Target,
    Frame,
}
pub const NAMES: [&str; 11] = [
    "進入 main", "前置工作（元件路徑與錯誤處理）", "建立主視窗", "尋找欄與空白文件", "Direct2D 工廠", "DirectWrite 工廠",
    "文字格式", "第一次字寬量測", "ShowWindow", "建立繪圖目標", "第一個完整畫面",
];
/// Name of the line in a result file that says what drew the window.
pub const DRAWN_BY: &str = "繪圖方式";

/// 100 ns units since 1601; zero until marked.
static TIMES: [AtomicU64; NAMES.len()] = [const { AtomicU64::new(0) }; NAMES.len()];
/// A file was named on the command line: an empty window is not yet the first frame.
static WANTS_FILE: AtomicBool = AtomicBool::new(false);
static OPENING: Mutex<Option<Opening>> = Mutex::new(None);
static OUT: OnceLock<PathBuf> = OnceLock::new();
static RENDERER: OnceLock<&str> = OnceLock::new();

fn ticks(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}
pub fn now() -> u64 {
    ticks(unsafe { GetSystemTimePreciseAsFileTime() })
}
/// The exit time is unavailable until the process has ended.
pub fn times(process: HANDLE) -> (Option<u64>, Option<u64>) {
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    if unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) }.is_err() {
        return (None, None);
    }
    let recorded = |t| Some(ticks(t)).filter(|&v| v != 0);
    (recorded(c), recorded(e))
}
/// Milliseconds. The creation time is coarser than the other marks, so this may be slightly negative.
pub fn since(from: u64, to: u64) -> Option<f64> {
    (from != 0 && to != 0).then(|| (to as i128 - from as i128) as f64 / 1e4)
}

/// Only the first time counts.
pub fn mark(at: At) {
    let _ = TIMES[at as usize].compare_exchange(0, now(), Ordering::Relaxed, Ordering::Relaxed);
}
/// Each mark in milliseconds after this process was created.
pub fn own() -> [Option<f64>; NAMES.len()] {
    let born = times(unsafe { GetCurrentProcess() }).0;
    std::array::from_fn(|i| since(born?, TIMES[i].load(Ordering::Relaxed)))
}

/// The last word of `--bench-start <result file> <file> [how]`.
pub fn how(args: &[OsString]) -> Option<&str> {
    match args {
        [flag, _, _, how] if flag == "--bench-start" => how.to_str(),
        _ => None,
    }
}
/// Runs that a measurement steers, instead of ending at their first frame.
pub fn driven(how: &str) -> bool {
    matches!(how, "switch" | "draw-software" | "draw-hardware")
}

/// Reads `--bench-start`: an ordinary start that times itself. Returns the file to
/// open for it.
pub fn arguments(args: &[OsString]) -> Option<OsString> {
    let (file, report) = target(args);
    if let Some(out) = report {
        let _ = OUT.set(out);
    }
    if let Some(opening) = Opening::new(args, file.as_ref()) {
        *OPENING.lock().unwrap() = Some(opening);
        WANTS_FILE.store(true, Ordering::Relaxed);
    }
    file
}

struct Opening {
    files: HashSet<OsString>,
    timed: bool,
    started: Instant,
    limit: Duration,
}

impl Opening {
    fn key(path: &Path) -> OsString {
        crate::files::name_key(&std::path::absolute(path).unwrap_or_else(|_| path.to_owned()))
    }

    fn new(args: &[OsString], file: Option<&OsString>) -> Option<Self> {
        let files = match file {
            Some(path) => std::slice::from_ref(path),
            None if args.first().is_some_and(|a| a != "--bench" && a != "--bench-start" && a != "--bench-window") => args,
            None => return None,
        };
        Some(Self {
            files: files.iter().map(|p| Self::key(Path::new(p))).collect(),
            timed: file.is_some(),
            started: Instant::now(),
            limit: Duration::from_secs(if how(args).is_some_and(driven) { 180 } else { 30 }),
        })
    }

    /// Some only after the last file requested at startup has failed.
    fn failed(&mut self, path: &Path) -> Option<bool> {
        (self.files.remove(&Self::key(path)) && self.files.is_empty()).then_some(self.timed)
    }

    fn expired(&self, elapsed: Duration) -> bool {
        elapsed >= self.limit
    }
}

fn failed(timed: bool) -> bool {
    WANTS_FILE.store(false, Ordering::Relaxed);
    if timed {
        crate::bench::automation_error("量測啟動時未能開啟指定檔案或等到首個完整畫面");
    }
    timed
}

/// Consume only the terminal outcome. Reporting (including stderr) belongs
/// to the caller, after the opening lock has been released.
fn take_finished(pending: &Mutex<Option<Opening>>, decide: impl FnOnce(&mut Opening) -> Option<bool>) -> Option<bool> {
    let mut slot = pending.lock().unwrap();
    let timed = decide(slot.as_mut()?)?;
    slot.take();
    Some(timed)
}

pub(crate) fn open_failed(path: &Path) -> bool {
    if !awaiting_frame() || !WANTS_FILE.load(Ordering::Relaxed) {
        return false;
    }
    take_finished(&OPENING, |o| o.failed(path)).is_some_and(failed)
}

/// A cancelled request or an early refusal may have no worker result. Check
/// from the window's existing timer, without adding a thread to startup.
pub(crate) fn check_open(a: &mut crate::app::App) {
    if !awaiting_frame() || !WANTS_FILE.load(Ordering::Relaxed) {
        return;
    }
    check_open_with(a, &OPENING, failed);
}

fn check_open_with(a: &mut crate::app::App, pending: &Mutex<Option<Opening>>, report: impl FnOnce(bool) -> bool) {
    let timed = take_finished(pending, |opening| {
        if !opening.timed && a.tabs.iter().any(|t| t.buf.wanted().is_some()) {
            return None;
        }
        opening.expired(opening.started.elapsed()).then_some(opening.timed)
    });
    if timed.is_some_and(report) && !a.unsaved() {
        a.quit = true;
    }
}

fn target(args: &[OsString]) -> (Option<OsString>, Option<PathBuf>) {
    match args {
        [flag, out, file, ..] if flag == "--bench-start" => {
            (Some(file.clone()), (!how(args).is_some_and(driven)).then(|| out.into()))
        }
        _ => (None, None),
    }
}

/// What draws first and whether to look for the graphics card, when a measurement
/// says otherwise than usual. `hardware` is how every start used to draw.
pub fn drawing(base: D2D1_RENDER_TARGET_TYPE, card: Card) -> (D2D1_RENDER_TARGET_TYPE, Card) {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match how(&args) {
        Some("hardware") => (D2D1_RENDER_TARGET_TYPE_DEFAULT, Card::off()),
        Some("software" | "draw-software" | "draw-hardware") => (base, Card::off()),
        _ => (base, card),
    }
}
/// Notes whether the first render target draws with the graphics card.
pub fn drawn_by(t: &ID2D1HwndRenderTarget) {
    let is = |r#type| {
        let p = D2D1_RENDER_TARGET_PROPERTIES { r#type, ..Default::default() };
        unsafe { t.IsSupported(&p) }.as_bool()
    };
    RENDERER.get_or_init(|| {
        if is(D2D1_RENDER_TARGET_TYPE_HARDWARE) {
            "硬體（顯示卡）"
        } else if is(D2D1_RENDER_TARGET_TYPE_SOFTWARE) {
            "軟體"
        } else {
            "不明"
        }
    });
}
pub fn renderer() -> &'static str {
    RENDERER.get().copied().unwrap_or("未記錄")
}

pub fn awaiting_frame() -> bool {
    TIMES[At::Frame as usize].load(Ordering::Relaxed) == 0
}

fn first(wants_file: bool, has_file: bool, pending: usize, awaiting: bool) -> bool {
    awaiting && pending == 0 && (!wants_file || has_file)
}

/// Called for every complete frame. True when this run has nothing left to do.
pub fn frame(has_file: bool, pending: usize) -> bool {
    if !first(WANTS_FILE.load(Ordering::Relaxed), has_file, pending, awaiting_frame()) {
        return false;
    }
    mark(At::Frame);
    crate::modules::first_frame();
    OPENING.lock().unwrap().take();
    let Some(out) = OUT.get() else { return false };
    if crate::bench::automation_failed() {
        return false;
    }
    let mut text: String = NAMES.iter().zip(own()).filter_map(|(n, ms)| Some(format!("{n}\t{:.3}\r\n", ms?))).collect();
    text += &format!("{DRAWN_BY}\t{}\r\n", renderer());
    text += &crate::modules::lines();
    if let Err(e) = crate::bench::write_child(out, &text) {
        crate::bench::automation_error(&format!("無法寫入啟動量測報告（{e}）"));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_initial_measurement_file_can_end_a_timed_start_on_error() {
        let args = ["--bench-start", "out", "missing.txt"].map(OsString::from);
        let mut timed = Opening::new(&args, target(&args).0.as_ref()).unwrap();
        assert_eq!(timed.failed(Path::new("another.txt")), None);
        assert!(!timed.expired(Duration::ZERO));
        assert!(timed.expired(Duration::from_secs(30)));
        let driven = ["--bench-start", "out", "sample.txt", "switch"].map(OsString::from);
        let driver = Opening::new(&driven, target(&driven).0.as_ref()).unwrap();
        assert!(!driver.expired(Duration::from_secs(30)));
        assert!(driver.expired(Duration::from_secs(180)));
        assert_eq!(timed.failed(Path::new("missing.txt")), Some(true));
        assert_eq!(timed.failed(Path::new("missing.txt")), None);
        let mut plain = Opening::new(&["a".into(), "b".into()], None).unwrap();
        assert_eq!(plain.failed(Path::new("b")), None);
        assert_eq!(plain.failed(Path::new("a")), Some(false));
        for flag in ["--bench", "--bench-window"] {
            assert!(Opening::new(&[flag.into()], None).is_none());
        }
    }

    #[test]
    fn startup_only_releases_the_last_failure_and_never_reports_under_the_lock() {
        let pending = Mutex::new(Opening::new(&["a".into(), "b".into()], None));
        for (file, expected) in [("other", None), ("b", None), ("a", Some(false)), ("a", None)] {
            let finished = take_finished(&pending, |opening| opening.failed(Path::new(file)));
            assert_eq!(finished, expected);
            assert_eq!(pending.try_lock().unwrap().is_none(), file == "a");
        }
    }

    #[test]
    fn startup_timeout_waits_for_ordinary_opens_and_preserves_unsaved_edits() {
        use crate::app::App;
        use windows::Win32::Foundation::HWND;

        for (timed, dirty) in [(false, false), (true, false), (true, true)] {
            let file = OsString::from("sample.txt");
            let mut opening = Opening::new(std::slice::from_ref(&file), timed.then_some(&file)).unwrap();
            opening.limit = Duration::ZERO;
            let pending = Mutex::new(Some(opening));
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            if dirty {
                a.tab_mut().buf.doc.edit(0, 0, b"keep", 0, fastedit_core::EditKind::Single);
            }
            a.tab_mut().buf.pretend_opening(file.into(), false);
            let mut reports = Vec::new();
            let mut report = |is_timed| {
                assert!(pending.try_lock().unwrap().is_none());
                reports.push(is_timed);
                is_timed
            };
            check_open_with(&mut a, &pending, &mut report);
            assert_eq!(pending.lock().unwrap().is_none(), timed);
            assert_eq!(a.quit, timed && !dirty);
            a.tab_mut().buf.pretend_arrived();
            check_open_with(&mut a, &pending, &mut report);
            check_open_with(&mut a, &pending, &mut report);
            assert_eq!(reports, [timed]);
            assert!(pending.lock().unwrap().is_none());
            assert_eq!((a.quit, a.unsaved()), (timed && !dirty, dirty));
        }
    }

    #[test]
    fn missing_process_times_do_not_become_elapsed_milliseconds() {
        assert_eq!(since(0, 100), None);
        assert_eq!(since(100, 0), None);
        assert_eq!(since(20_000, 15_000), Some(-0.5));
        assert_eq!(times(HANDLE::default()), (None, None));
    }

    #[test]
    fn a_driven_child_never_publishes_its_first_frame_as_the_result() {
        for (name, driver) in [("switch", true), ("draw-hardware", true), ("draw-software", true),
                               ("hardware", false), ("software", false)] {
            let args = ["--bench-start", "out", "file", name].map(OsString::from);
            assert_eq!(how(&args), Some(name));
            assert_eq!(driven(name), driver);
            assert_eq!(how(&args[..3]), None);
            assert_eq!(how(&args[1..]), None);
        }
        let args = ["--bench-start", "out", "file", "switch"].map(OsString::from);
        assert_eq!(target(&args), (Some(OsString::from("file")), None));
        assert_eq!(target(&args[..3]), (Some(OsString::from("file")), Some("out".into())));
        assert_eq!(target(&args[1..]), (None, None));
        assert!(!first(true, false, 0, true));
        assert!(!first(true, true, 1, true));
        assert!(first(true, true, 0, true));
        assert!(first(false, false, 0, true));
        assert!(!first(true, true, 0, false));
    }
}
