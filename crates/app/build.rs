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
        // Showing the first screen needs none of these, so each is loaded at its first
        // call, from where main has said libraries may come from. tools/check_exe.py
        // fails a release that links one of them at start after all.
        let measuring: &[&str] = if std::env::var_os("CARGO_FEATURE_BENCH").is_none() {
            &[]
        } else {
            &["version"]
        };
        for n in ["advapi32", "crypt32", "combase", "comdlg32", "ole32", "oleaut32", "shell32"].iter().chain(measuring) {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{n}.dll");
        }
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        // The unit tests call fewer of them than the program does.
        println!("cargo:rustc-link-arg-bins=/IGNORE:4199");
    } else {
        // Cross-compiling for tests on Linux.
        let out = PathBuf::from(var("OUT_DIR")).join("app.res.o");
        let ok = std::process::Command::new("x86_64-w64-mingw32-windres").arg("app.rc").arg("-o").arg(&out).status();
        assert!(ok.is_ok_and(|s| s.success()), "windres failed");
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}
