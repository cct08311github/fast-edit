//! Which modules Windows had loaded on entering main and by the first complete frame.
//! Only file names are ever written, never paths.
use crate::files::wide;
use std::path::Path;
use std::sync::OnceLock;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::LibraryLoader::{GetModuleFileNameW, GetModuleHandleW};
use windows::Win32::System::ProcessStatus::K32EnumProcessModules;
use windows::Win32::System::Threading::GetCurrentProcess;

static AT_MAIN: OnceLock<Option<Vec<String>>> = OnceLock::new();
/// Full paths: loaded on entering main, and added up to the first frame.
static SEEN: OnceLock<Option<[Vec<String>; 2]>> = OnceLock::new();

fn module_count(ok: bool, needed: u32, capacity: usize) -> Option<usize> {
    let bytes = needed as usize;
    let size = size_of::<HMODULE>();
    let count = bytes / size;
    (ok && bytes.is_multiple_of(size) && (1..=capacity).contains(&count)).then_some(count)
}

/// The K32 form is part of kernel32, so asking loads nothing.
fn loaded() -> Option<Vec<String>> {
    let mut m = [HMODULE::default(); 1024];
    let mut needed = 0;
    let ok = unsafe { K32EnumProcessModules(GetCurrentProcess(), m.as_mut_ptr(), size_of_val(&m) as u32, &mut needed) };
    let n = module_count(ok.as_bool(), needed, m.len())?;
    // Resolve names in this snapshot. A handle may be invalid or reused by
    // the time of the next one. Reuse the buffer during the startup measurement.
    let mut buffer = vec![0u16; 32768];
    m[..n].iter().map(|&m| path(m, &mut buffer)).collect()
}
fn path(m: HMODULE, b: &mut [u16]) -> Option<String> {
    let n = unsafe { GetModuleFileNameW(Some(m), b) } as usize;
    (n > 0 && n < b.len()).then(|| String::from_utf16_lossy(&b[..n]))
}
/// Call first thing in main.
pub fn enter() {
    let _ = AT_MAIN.set(loaded());
}
/// Call once the time of the first frame has been taken.
pub fn first_frame() {
    let before = AT_MAIN.get().and_then(Option::as_deref);
    let _ = SEEN.set(before.zip(loaded()).map(|(old, now)| snapshots(old, now)));
}

fn snapshots(before: &[String], now: Vec<String>) -> [Vec<String>; 2] {
    [before.to_vec(), now.into_iter().filter(|path| !before.contains(path)).collect()]
}

/// What a version block holds under `key`, as UTF-16 units; `unit` is the bytes per
/// counted item. `None` unless all of it lies inside the block.
fn query(block: &[u8], key: &str, unit: usize) -> Option<Vec<u16>> {
    let key = wide(key);
    let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
    let ok = unsafe { VerQueryValueW(block.as_ptr().cast(), PCWSTR(key.as_ptr()), &mut p, &mut len) };
    if !ok.as_bool() || p.is_null() {
        return None;
    }
    version_field(block, p.cast(), len as usize, unit)
}

// Only read the original allocation. The returned pointer supplies an offset.
fn version_field(block: &[u8], p: *const u8, len: usize, unit: usize) -> Option<Vec<u16>> {
    let at = (p as usize).checked_sub(block.as_ptr() as usize)?;
    let end = at.checked_add(len.checked_mul(unit)?)?;
    Some(block.get(at..end)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect())
}
fn language_pairs(words: &[u16]) -> impl Iterator<Item = (u16, u16)> + '_ {
    words.chunks_exact(2).map(|pair| (pair[0], pair[1])).chain([(0x409, 1200), (0x409, 1252)])
}

/// The company a file says made it.
fn company(path: &str) -> Option<String> {
    let path = wide(path);
    let n = unsafe { GetFileVersionInfoSizeW(PCWSTR(path.as_ptr()), None) };
    if n == 0 {
        return None;
    }
    let mut block = vec![0u8; n as usize];
    unsafe { GetFileVersionInfoW(PCWSTR(path.as_ptr()), None, n, block.as_mut_ptr().cast()) }.ok()?;
    // (language, code page) pairs; some files name none that matches, so usual ones follow.
    let languages = query(&block, "\\VarFileInfo\\Translation", 1).unwrap_or_default();
    let mut pairs = language_pairs(&languages);
    pairs.find_map(|(language, page)| {
        let s = query(&block, &format!("\\StringFileInfo\\{language:04x}{page:04x}\\CompanyName"), 2)?;
        let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        Some(String::from_utf16_lossy(&s[..n]))
    })
}

fn name(path: &str) -> String {
    Path::new(path).file_name().map_or_else(|| "（不明）".into(), |n| n.to_string_lossy().into_owned())
}
/// File names of those not from Microsoft, by their own account, this program aside.
fn others(seen: &[Vec<String>; 2]) -> Vec<String> {
    let own = unsafe { GetModuleHandleW(None) }.ok().and_then(|m| path(m, &mut vec![0; 32768])).unwrap_or_default();
    let all = seen.iter().flatten().filter(|p| **p != own);
    all.filter(|p| !company(p).is_some_and(|c| c.starts_with("Microsoft"))).map(|p| name(p)).collect()
}
fn names(paths: &[String]) -> Vec<String> {
    paths.iter().map(|p| name(p)).collect()
}

/// Lines for the result file of one start.
pub fn lines() -> String {
    module_lines(SEEN.get().and_then(Option::as_ref))
}

fn module_lines(seen: Option<&[Vec<String>; 2]>) -> String {
    let Some(seen) = seen else { return "模組清單\t未完整記錄\r\n".into() };
    let row = |title: &str, v: Vec<String>| format!("{title}\t{}\t{}\r\n", v.len(), v.join(", "));
    row("模組：進入 main 時", names(&seen[0])) + &row("模組：到第一個畫面新增", names(&seen[1])) + &row("非 Microsoft 的模組", others(seen))
}

/// File names separated by commas, in lines of about 100 characters.
fn wrap(names: &[String]) -> Vec<String> {
    let mut lines: Vec<String> = vec![];
    for n in names {
        match lines.last_mut() {
            Some(l) if l.len() + n.len() < 100 => *l += &format!(", {n}"),
            _ => lines.push(format!("    {n}")),
        }
    }
    lines
}

/// The section of the report. `main` and `frame` are when those happened, in
/// milliseconds after the process was created.
pub fn report(main: Option<f64>, frame: Option<f64>) -> Vec<String> {
    let Some(seen) = SEEN.get().and_then(Option::as_ref) else { return vec!["模組清單未完整記錄".into()] };
    let (first, added) = (seen[0].len(), seen[1].len());
    let mut r = vec![format!("進入 main 時：{first} 個")];
    r.extend(wrap(&names(&seen[0])));
    r.push(format!("到第一個完整畫面之間新增：{added} 個"));
    r.extend(wrap(&names(&seen[1])));
    let others = others(seen);
    r.push(format!("非 Microsoft 的模組（依檔案自述的公司名稱判斷，不是簽章驗證；含讀不到版本資訊者）：{} 個", others.len()));
    r.extend(wrap(&others));
    let each = |title: &str, ms: Option<f64>, n: usize| match ms {
        Some(ms) if n > 0 => format!("參考  {title}：{ms:.1} 毫秒 ÷ {n} 個 = {:.1} 毫秒", ms / n as f64),
        _ => format!("參考  {title}：—"),
    };
    r.push(each("進入 main 前的時間 ÷ 模組數", main, first));
    r.push(each("main 到第一個畫面的時間 ÷ 新增模組數", frame.zip(main).map(|(f, m)| f - m), added));
    r.push(format!("對照  只啟動就結束（--bench-exit）停在進入 main：載入 {first} 個模組"));
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_or_missing_module_lists_cannot_mean_zero_modules() {
        let bytes = size_of::<HMODULE>() as u32;
        assert_eq!(module_count(true, bytes * 1024, 1024), Some(1024));
        for (ok, needed) in [(false, bytes), (true, 0), (true, bytes + 1), (true, bytes * 1025)] {
            assert_eq!(module_count(ok, needed, 1024), None);
        }
        let missing = module_lines(None);
        assert!(missing.contains("未完整記錄"));
        assert!(!missing.contains("\t0\t"));
    }

    #[test]
    fn a_partial_language_entry_cannot_shift_the_fallback_pairs() {
        assert_eq!(language_pairs(&[0x404, 950, 0x411]).collect::<Vec<_>>(),
            [(0x404, 950), (0x409, 1200), (0x409, 1252)]);
        assert_eq!(language_pairs(&[]).collect::<Vec<_>>(), [(0x409, 1200), (0x409, 1252)]);
    }

    #[test]
    fn version_fields_must_fit_in_the_returned_block() {
        let block = [0, 0, 0x09, 0x04, 0xb0, 0x04];
        let p = block.as_ptr();
        let field = |address, len, unit| version_field(&block, address, len, unit);
        assert_eq!(field(p.wrapping_add(2), 4, 1), Some(vec![0x409, 1200]));
        assert_eq!(field(p.wrapping_add(2), 2, 2), Some(vec![0x409, 1200]));
        assert_eq!(field(p.wrapping_add(6), 0, 2), Some(vec![]));
        assert!(field(p.wrapping_sub(1), 1, 2).is_none());
        assert!(field(p.wrapping_add(7), 0, 1).is_none());
        assert!(field(p.wrapping_add(3), 2, 2).is_none());
        assert!(field(p, usize::MAX, 2).is_none());
        assert!(field(p.wrapping_add(2), usize::MAX, 1).is_none());
    }

    #[test]
    fn wrapping_keeps_whole_names_and_indents_each_new_line() {
        assert!(wrap(&[]).is_empty());
        let long = "a".repeat(90);
        assert_eq!(wrap(&[long.clone(), "b.dll".into()]), [format!("    {long}, b.dll")]);
        assert_eq!(wrap(&[long.clone(), "bb.dll".into(), "cc.dll".into()]),
            [format!("    {long}"), "    bb.dll, cc.dll".into()]);
        let single = "字".repeat(101);
        assert_eq!(wrap(std::slice::from_ref(&single)), [format!("    {single}")]);
    }

    #[test]
    fn the_first_snapshot_survives_unloading_and_address_reuse() {
        let before = vec![r"C:\first\first.dll".to_string(), r"C:\same\same.dll".to_string()];
        let after = vec![r"C:\later\later.dll".to_string(), before[1].clone()];
        let seen = snapshots(&before, after);
        assert_eq!(names(&seen[0]), ["first.dll", "same.dll"]);
        assert_eq!(names(&seen[1]), ["later.dll"]);
    }
}
