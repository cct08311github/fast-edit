#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#[cfg(windows)]
mod app;
#[cfg(all(windows, feature = "bench"))]
mod bench;
#[cfg(windows)]
mod files;
#[cfg(windows)]
mod gfx;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    window::run();
}
#[cfg(not(windows))]
fn main() {
    eprintln!("FastEdit runs on Windows only. The engine is tested with: cargo test");
}
