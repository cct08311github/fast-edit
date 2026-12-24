#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(windows)]
mod app;
#[cfg(all(windows, feature = "bench"))]
mod bench;
#[cfg(all(windows, feature = "bench"))]
mod boot;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod gfx;
#[cfg(all(windows, feature = "bench"))]
mod modules;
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
    window::run();
}
#[cfg(not(windows))]
fn main() {
    eprintln!("FastEdit runs on Windows only. The engine is tested with: cargo test");
}
