//! Embeds app.manifest, without any third-party build tool.
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=app.rc");
    let var = |n: &str| std::env::var(n).unwrap_or_default();
    if var("CARGO_CFG_TARGET_OS") != "windows" {
        return;
    }
    if var("CARGO_CFG_TARGET_ENV") == "msvc" {
        println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}/app.manifest", var("CARGO_MANIFEST_DIR"));
    } else {
        // Cross-compiling for tests on Linux.
        let out = PathBuf::from(var("OUT_DIR")).join("app.res.o");
        let ok = std::process::Command::new("x86_64-w64-mingw32-windres").arg("app.rc").arg("-o").arg(&out).status();
        assert!(ok.is_ok_and(|s| s.success()), "windres failed");
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}
