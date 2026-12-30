#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(windows)]
mod app;
#[cfg(any(windows, test))]
pub mod background;
#[cfg(all(windows, feature = "bench"))]
mod bench;
#[cfg(all(windows, feature = "bench"))]
mod boot;
#[cfg(windows)]
mod card;
#[cfg(windows)]
mod closing;
#[cfg(windows)]
mod commands;
#[cfg(windows)]
mod conversion;
#[cfg(any(windows, test))]
mod diagnostics;
#[cfg(windows)]
mod draw;
#[cfg(windows)]
mod edit;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod find;
#[cfg(any(windows, test))]
mod font_files;
#[cfg(windows)]
mod gfx;
#[cfg(all(windows, feature = "bench"))]
mod modules;
#[cfg(any(windows, test))]
mod instance;
#[cfg(any(test, all(windows, feature = "bench")))]
mod key_timing;
#[cfg(windows)]
mod memory;
#[cfg(windows)]
mod mouse;
#[cfg(windows)]
mod opening;
#[cfg(any(windows, test))]
mod protection;
#[cfg(all(windows, any(test, feature = "bench")))]
mod process_usage;
#[cfg(all(windows, test))]
mod resources;
#[cfg(windows)]
mod file_actions;
#[cfg(windows)]
mod separate;
#[cfg(windows)]
mod session;
#[cfg(windows)]
mod shelving;
#[cfg(any(test, all(windows, feature = "bench")))]
mod stall;
#[cfg(windows)]
mod switching;
#[cfg(windows)]
mod tab;
#[cfg(windows)]
mod tabs;
#[cfg(any(windows, test))]
mod text;
#[cfg(windows)]
mod view;
#[cfg(windows)]
mod watch;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    // Ends at once, to measure what merely starting this program costs.
    #[cfg(feature = "bench")]
    if std::env::args_os().nth(1).is_some_and(|a| a == "--bench-exit") {
        return;
    }
    #[cfg(feature = "bench")]
    {
        boot::mark(boot::At::Main);
        modules::enter();
    }
    system_libraries_only();
    window::install_panic_report();
    if let Some(startup) = instance::launch() {
        diagnostics::install_native();
        window::run(startup);
        diagnostics::finish();
        #[cfg(feature = "bench")]
        if bench::automation_failed() {
            std::process::exit(1);
        }
    }
}

/// Libraries loaded from here on, the delayed ones included, come from the Windows
/// system folder only. The linker's flag covers just those loaded with the program,
/// so nothing may run if this cannot be arranged.
#[cfg(windows)]
fn system_libraries_only() {
    use windows::core::{w, PCWSTR};
    use windows::Win32::System::LibraryLoader::{SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32};
    use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
    if let Err(e) = unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } {
        // The code only: wording the error could itself load a library.
        let t = files::wide(format!("無法啟動：不能限定元件只從 Windows 系統資料夾載入（錯誤 {:#010X}）", e.code().0));
        unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("FastEdit"), MB_ICONERROR) };
        std::process::exit(1);
    }
}
#[cfg(not(windows))]
fn main() {
    eprintln!("FastEdit runs on Windows only. The engine is tested with: cargo test");
}
