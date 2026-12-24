//! When each step of starting up happened, on the clock Windows stamps new processes with.
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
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
static OUT: OnceLock<PathBuf> = OnceLock::new();
static RENDERER: OnceLock<&str> = OnceLock::new();

fn ticks(t: FILETIME) -> u64 {
    (t.dwHighDateTime as u64) << 32 | t.dwLowDateTime as u64
}
pub fn now() -> u64 {
    ticks(unsafe { GetSystemTimePreciseAsFileTime() })
}
/// When a process was created and when it ended; zero if Windows will not say, or not yet.
pub fn times(process: HANDLE) -> (u64, u64) {
    let [mut c, mut e, mut k, mut u] = [FILETIME::default(); 4];
    let _ = unsafe { GetProcessTimes(process, &mut c, &mut e, &mut k, &mut u) };
    (ticks(c), ticks(e))
}
/// Milliseconds. The creation time is coarser than the other marks, so this may be slightly negative.
pub fn since(from: u64, to: u64) -> f64 {
    (to as i64 - from as i64) as f64 / 1e4
}

/// Only the first time counts.
pub fn mark(at: At) {
    let _ = TIMES[at as usize].compare_exchange(0, now(), Ordering::Relaxed, Ordering::Relaxed);
}
/// Each mark in milliseconds after this process was created.
pub fn own() -> [Option<f64>; NAMES.len()] {
    let born = times(unsafe { GetCurrentProcess() }).0;
    std::array::from_fn(|i| Some(TIMES[i].load(Ordering::Relaxed)).filter(|&t| t != 0).map(|t| since(born, t)))
}

/// Reads `--bench-start <result file> <file> [software]`: an ordinary start that
/// times itself. Returns the file to open for it.
pub fn arguments(args: &[OsString]) -> Option<OsString> {
    let file = match args {
        [flag, out, file, ..] if flag == "--bench-start" => {
            let _ = OUT.set(out.into());
            Some(file.clone())
        }
        _ => None,
    };
    let plain = args.first().is_some_and(|a| a != "--bench" && a != "--bench-start");
    WANTS_FILE.store(plain || file.is_some(), Ordering::Relaxed);
    file
}

/// The render target to ask for: software drawing only when a measurement says so.
pub fn target_kind(mut p: D2D1_RENDER_TARGET_PROPERTIES) -> D2D1_RENDER_TARGET_PROPERTIES {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if matches!(&args[..], [flag, _, _, how] if flag == "--bench-start" && how == "software") {
        p.r#type = D2D1_RENDER_TARGET_TYPE_SOFTWARE;
    }
    p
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

/// Called for every complete frame. True when this run has nothing left to do.
pub fn frame(has_file: bool, pending: usize) -> bool {
    let waiting = pending > 0 || (WANTS_FILE.load(Ordering::Relaxed) && !has_file);
    if waiting || TIMES[At::Frame as usize].load(Ordering::Relaxed) != 0 {
        return false;
    }
    mark(At::Frame);
    crate::modules::first_frame();
    let Some(out) = OUT.get() else { return false };
    let mut text: String = NAMES.iter().zip(own()).filter_map(|(n, ms)| Some(format!("{n}\t{:.3}\r\n", ms?))).collect();
    text += &format!("{DRAWN_BY}\t{}\r\n", renderer());
    text += &crate::modules::lines();
    let _ = std::fs::File::create_new(out).and_then(|mut f| std::io::Write::write_all(&mut f, text.as_bytes()));
    true
}
