//! Text diagnostics have a closed schema. Do not add arbitrary messages,
//! paths, arguments, panic payloads, memory dumps or process addresses.
use std::fmt::Write;
use std::panic::Location;

#[cfg(windows)]
mod platform;
// What this thread has reported, for the tests that only need to know that.
#[cfg(test)]
thread_local!(pub static SEEN: std::cell::RefCell<Vec<Stage>> = const { std::cell::RefCell::new(Vec::new()) });

#[cfg(all(windows, test))]
pub(crate) use platform::test_output;

#[cfg(windows)]
pub use platform::{failure, finish, install_native, missed, panic_report};

/// Stable event codes are available even when an OS error is not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum Stage {
    Start = 1,
    Open = 2,
    Read = 3,
    Save = 4,
    Copy = 5,
    FileAction = 6,
    Convert = 7,
    Session = 8,
    Backup = 9,
    Restore = 10,
    Input = 11,
    Command = 12,
    Search = 13,
    Clipboard = 14,
    Watch = 15,
    Position = 16,
    Panic = 90,
    Exception = 91,
}

/// A static source location is reduced to a known unit and a line number
/// before crossing the logging boundary. Dependencies may embed build paths.
fn unit(path: &str) -> &'static str {
    macro_rules! known {
        ($($name:literal),+ $(,)?) => {
            match path.rsplit(['/', '\\']).next() {
                $(Some(concat!($name, ".rs")) => $name,)+
                _ => "other",
            }
        };
    }
    known!(
        "access", "app", "background", "backup", "batch", "bench", "boot", "button", "card",
        "characters", "checkpoint", "closing", "command", "commands", "compare", "conversion",
        "convert", "copying", "crash", "d2d", "diagnostics", "document", "doing", "draft", "drag", "draw", "edit",
        "efs", "encoding", "field", "file_actions", "filelist", "files", "find", "font_files",
        "gfx", "icons", "input", "instance", "interruption", "key_timing", "keys", "launch",
        "lib", "list", "listener", "local", "location", "main", "manual", "memory", "mod",
        "modules", "mouse", "move_commit", "movement", "native", "network", "open", "opening",
        "operation_tests", "operations", "paint", "paste", "pieces", "place", "platform", "pool",
        "process_usage", "protection", "queued", "race", "redirect", "reparse", "replay", "reply_frame", "requests_test", "resolve",
        "resources", "restore", "retained", "rows", "samples", "save_link", "scrollbar",
        "search", "separate", "session", "settings", "shelf", "shelving", "source", "stall",
        "status", "store", "streams", "switching", "tab", "tabs", "tabstrip", "tests", "text",
        "theme", "timing", "toast", "tooltip", "transform", "tree", "unicode", "view", "watch",
        "watchplan", "window",
    )
}

/// A failing page can be painted many times and retried in the background.
/// Only the first failure in one uninterrupted wait needs a log entry.
#[derive(Default)]
pub(crate) struct ReadWarning(Option<u64>);

impl ReadWarning {
    pub(crate) fn update(&mut self, failed_source: Option<u64>) -> bool {
        let report = failed_source.is_some() && failed_source != self.0;
        self.0 = failed_source;
        report
    }
}

const FRAMES: usize = 12;

#[derive(Clone, Copy, Default)]
struct Stack {
    // At most FRAMES offsets into the *main image*; no DLL names or addresses.
    rvas: [u32; FRAMES],
    len: usize,
}

fn rva(base: usize, size: u32, pc: usize) -> Option<u32> {
    if base == 0 || base.checked_add(size as usize).is_none() { return None }
    pc.checked_sub(base).filter(|&n| n < size as usize).map(|n| n as u32)
}

impl Stack {
    fn in_image(base: usize, size: u32, addresses: impl IntoIterator<Item = usize>) -> Self {
        let mut stack = Self::default();
        for pc in addresses {
            let Some(offset) = rva(base, size, pc) else { continue };
            stack.rvas[stack.len] = offset;
            stack.len += 1;
            if stack.len == FRAMES { break }
        }
        stack
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Record {
    utc: [u16; 7],
    stage: Stage,
    error: Option<i32>,
    source: &'static str,
    line: u32,
    stack: Stack,
}

impl Record {
    fn new(utc: [u16; 7], stage: Stage, error: Option<i32>, site: Option<&Location<'_>>, stack: Stack) -> Self {
        let (source, line) = site.map_or(("other", 0), |at| (unit(at.file()), at.line()));
        Self { utc, stage, error, source, line, stack }
    }

    pub(crate) fn name(&self) -> String {
        let [y, m, d, ..] = self.utc;
        let kind = if matches!(self.stage, Stage::Panic | Stage::Exception) { "crash" } else { "error" };
        format!("{kind}-{y:04}{m:02}{d:02}.log")
    }

    fn location(&self) -> String {
        format!("{}.rs:{}", self.source, self.line)
    }

    pub(crate) fn line(&self) -> String {
        let [y, m, d, h, min, s, ms] = self.utc;
        let mut text = format!(
            "{y:04}-{m:02}-{d:02}T{h:02}:{min:02}:{s:02}.{ms:03}Z FastEdit {} event=E{:03} stage={:?} at={}",
            env!("CARGO_PKG_VERSION"), self.stage as u16, self.stage, self.location()
        );
        if let Some(error) = self.error {
            let _ = write!(text, " code=0x{error:08X}");
        }
        if self.stack.len != 0 {
            text.push_str(" exe+rva=");
            for (i, rva) in self.stack.rvas[..self.stack.len].iter().enumerate() {
                if i != 0 { text.push(',') }
                let _ = write!(text, "{rva:08X}");
            }
        }
        text.push('\n');
        text
    }
}

#[cfg(test)]
pub(crate) fn example(crash: bool) -> Record {
    Record::new([2026, 1, 3, 4, 5, 6, 7], if crash { Stage::Panic } else { Stage::Save }, Some(5), Some(Location::caller()), Stack::default())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workspace_sources_have_known_units_without_disclosing_directory_names() {
        use std::path::Path;
        fn check(dir: &Path) {
            for entry in std::fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let kind = entry.file_type().unwrap();
                let path = entry.path();
                if kind.is_dir() {
                    check(&path);
                } else if kind.is_file() && path.extension().is_some_and(|ext| ext == "rs") {
                    let file = path.file_name().unwrap().to_str().unwrap();
                    let name = path.file_stem().unwrap().to_str().unwrap();
                    for prefix in ["private/", "private\\"] {
                        let at = unit(&format!("{prefix}{file}"));
                        assert_eq!(at, name);
                        assert_ne!(at, "other");
                    }
                    assert_eq!(unit(&format!("{file}\nmessage")), "other");
                    assert_eq!(unit(&format!("unexpected-{file}")), "other");
                }
            }
        }
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        for package in ["app", "core", "ui"] {
            check(&crates.join(package).join("src"));
        }
    }

    #[test]
    fn diagnostics_only_include_known_code_units_and_relative_frames() {
        assert_eq!(unit(r"generated\user-input.rs"), "other");
        assert_eq!(unit("build/synthetic/tab.rs"), "tab");
        assert_eq!(unit("tab.rs\nsecond line"), "other");
        let mut r = example(false);
        r.stack = Stack::in_image(0x45670000, 0x2000, [0, 0x4566ffff, 0x45670123, 0x45671fff, 0x45672000, usize::MAX]);
        assert_eq!(r.name(), "error-20260103.log");
        let line = r.line();
        assert!(line.starts_with("2026-01-03T04:05:06.007Z FastEdit "));
        assert!(line.contains("event=E004 stage=Save at=diagnostics.rs:"));
        assert!(line.ends_with(" code=0x00000005 exe+rva=00000123,00001FFF\n"));
        assert_eq!(line.lines().count(), 1);
        assert!(!line.contains("4567"));
        assert_eq!(example(true).name(), "crash-20260103.log");
        assert_eq!(Stack::in_image(0, 400, [1]).len, 0);
        assert_eq!(Stack::in_image(usize::MAX, 2, [usize::MAX]).len, 0);
        assert_eq!(Stack::in_image(10, 100, 10..110).len, FRAMES);
    }

    #[test]
    fn closing_is_a_known_unit_without_exposing_the_build_path() {
        for path in [r"private\path\closing.rs", "private/path/closing.rs", "closing.rs"] {
            let record = Record { source: unit(path), line: 321, ..example(true) };
            assert_eq!(record.location(), "closing.rs:321");
            let line = record.line();
            assert!(line.contains("stage=Panic at=closing.rs:321 "));
            assert!(!line.contains("private"));
        }
        for path in ["closing.rs\nsecond line", "untrusted-closing.rs", "closing.rs.old"] {
            assert_eq!(unit(path), "other");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_failed_panic_log_still_reports_only_the_code_location() {
        // Without a synthetic log directory the test store refuses both writes.
        // Tests that configure the process-wide directory run in isolated children.
        assert!(crate::files::store::TEST_LOG_BASE.get().is_none());
        let site = Location::caller();
        assert_eq!(panic_report(Some(site)), (format!("diagnostics.rs:{}", site.line()), false));
        assert_eq!(panic_report(None), ("other.rs:0".into(), false));
    }

    #[test]
    fn page_warnings_do_not_flood_the_log_or_follow_the_next_read() {
        let mut state = ReadWarning::default();
        assert!(!state.update(None));
        assert!(state.update(Some(17)));
        for _ in 1..=1000 {
            assert!(!state.update(Some(17)));
        }
        assert!(!state.update(None));
        assert!(state.update(Some(17)));
        assert!(state.update(Some(18)));
        assert!(!state.update(None));
    }

    #[test]
    fn stable_codes_cover_failures_without_os_messages() {
        use Stage::*;
        for (stage, id) in [(Start, 1), (Open, 2), (Read, 3), (Save, 4), (Copy, 5), (FileAction, 6), (Convert, 7),
            (Session, 8), (Backup, 9), (Restore, 10), (Input, 11), (Command, 12),
            (Search, 13), (Clipboard, 14), (Watch, 15), (Position, 16), (Panic, 90), (Exception, 91)] {
            let record = Record::new([0; 7], stage, None, None, Stack::default());
            assert_eq!(stage as u16, id);
            assert!(record.line().contains(&format!("event=E{id:03} stage={stage:?} at=other.rs:0\n")));
        }
    }
}
