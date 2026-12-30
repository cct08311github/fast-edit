//! Switching, typing and scrolling with 200 tabs, memory with 100 larger files, and session restore.
use super::*;
use windows::Win32::System::Diagnostics::ToolHelp::*;

mod memory;
mod session;

fn open_batch(a: &mut App, paths: Vec<PathBuf>) -> Activity {
    let before = activity(a);
    a.open_now(paths);
    // Never count the last frame from the preceding test as this one.
    a.stats.shown = None;
    a.stats.want = Some(|a, visible| located(a, visible) && a.tab().buf.path.is_some() && a.tab().buf.wanted().is_none());
    before
}

fn opening_report(r: &mut Report, before: Activity) -> Result<(), String> {
    let ((pause, detail), after) = call(|a| (take_stall(a), activity(a)))?;
    r.check("開啟期間畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    let (paints, unchanged) = after.refreshes_since(&before);
    r.line(&format!("參考  開啟期間重繪 {} 次、背景工作續做計時器 {} 次", paints - unchanged, after.timers - before.timers));
    r.line(&format!("參考  開啟期間畫面更新要求 {paints} 次、畫面相同免送出 {unchanged} 次"));
    r.line(&format!("參考  開啟期間沿用完整頁籤列的次數：{}", after.strips - before.strips));
    Ok(())
}

const COUNT: usize = 200;
const SUB: &str = "fe-tabs";
/// Long enough to be shortened, and different at both ends.
fn name(i: usize) -> String {
    format!("{i:03} 量測用的很長檔名-頁籤列排版與省略-ａｂｃ全形-long-name-for-measuring-{i:03}.txt")
}

pub(super) fn run(r: &mut Report, dir: &Path) -> Result<(), String> {
    r.head(&format!("{COUNT} 個頁籤"));
    let recent = call(|a| a.recent_files.clone())?;
    let sub = dir.join(SUB);
    let folder = SampleDir::create(&sub).map_err(|e| e.to_string())?;
    let files: Vec<PathBuf> = (0..COUNT).map(|i| sub.join(name(i))).collect();
    let mut samples = Samples::default();
    let result = measure(r, &sub, &files, &mut samples);
    // Even if the window has already gone, finish clearing our own files.
    let paths: std::collections::HashSet<_> = samples.0.iter().map(|(path, _)| path.clone()).collect();
    let closed = call(move |a| close_samples(a, paths, recent));
    std::thread::sleep(Duration::from_millis(500));
    let cleaned = samples.cleanup();
    let removed = folder.remove();
    finish_batch(result, closed, cleaned.and(removed))?;
    memory::run(r, dir)?;
    session::run(r, dir)
}

fn close_samples(a: &mut App, paths: std::collections::HashSet<PathBuf>, recent: fastedit_core::shelf::RecentFiles) -> bool {
    a.stats.want = None;
    // finish_sample clears this guard only after it has declined to quit.
    if a.stats.typing.is_some() { return false }
    let verified = a.stats.measured.take();
    let ids: Vec<_> = a.tabs.iter().filter(|t| {
        t.file().is_some_and(|p| paths.contains(p)) && can_clear(t, verified)
    }).map(|t| t.id).collect();
    remove_samples(a, &ids, a.id());
    restore_recent(a, recent);
    !a.unsaved() && !a.tabs.iter().any(|t| t.file().is_some_and(|p| paths.contains(p)))
}

fn remove_samples(a: &mut App, ids: &[u64], home: u64) {
    let closed = std::mem::take(&mut a.closed);
    let recent = std::mem::take(&mut a.recent_files);
    a.remove_tabs(ids, home);
    a.closed = closed;
    a.recent_files = recent;
}

fn finish_batch(result: Result<(), String>, closed: Result<bool, String>, cleanup: io::Result<()>) -> Result<(), String> {
    let mut errors = Vec::new();
    if let Err(e) = result {
        errors.push(e);
    }
    match closed {
        Err(e) => errors.push(e),
        Ok(false) => errors.push("其他頁籤仍有修改，已保留並停止量測".into()),
        Ok(true) => {}
    }
    if let Err(e) = cleanup {
        errors.push(format!("頁籤量測暫存未能清理（{e}）"));
    }
    if errors.is_empty() { Ok(()) } else { Err(errors.join("\r\n")) }
}

fn measure(r: &mut Report, sub: &Path, files: &[PathBuf], samples: &mut Samples) -> Result<(), String> {
    let text = "第一行 line one\r\n".repeat(200);
    for f in files {
        continuing()?;
        samples.create(f).and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| e.to_string())?;
    }
    stall()?;
    let t = Instant::now();
    let asked = files.to_vec();
    // Past the question about so many, which nobody would answer here.
    let before = call(move |a| open_batch(a, asked))?;
    let folder = sub.to_owned();
    wait("開啟全部頁籤", LIMIT, move |a| {
        let ours = a.tabs.iter().filter(|t| t.buf.path.as_ref().is_some_and(|p| p.starts_with(&folder)) && t.buf.state != State::Loading);
        ours.count() == COUNT && a.frame_complete && a.stats.shown.is_some()
    })?;
    r.line(&format!("參考  一次開啟 {COUNT} 個小檔：{:.0} 毫秒", t.elapsed().as_secs_f64() * 1e3));
    opening_report(r, before)?;
    let m = own_usage()?;
    r.line(&format!("參考  記憶體：工作集 {:.1} MiB、私有 {:.1} MiB", m.working, m.private));

    // Left alone, once the threads that opened them have ended.
    std::thread::sleep(Duration::from_secs(4));
    let painted = call(|a| a.stats.paints)?;
    std::thread::sleep(Duration::from_secs(5));
    let (painted, threads) = (call(|a| a.stats.paints)? - painted, threads()?);
    r.check("閒置 5 秒內的重畫次數", painted as f64, "次", 20.0);
    r.check("閒置時的執行緒數", threads as f64, "條", 40.0);

    let total = call(|a| a.tabs.len())?;
    r.line(&format!("參考  測試檔 {COUNT} 份，含先前已開啟的檔案共 {total} 個頁籤"));
    if total < COUNT {
        return Err("量測期間頁籤數目減少".into());
    }
    let last = total - 1;
    let mut ms = vec![];
    for k in 0..40usize {
        // Near and far, so that the rows have to be scrolled too.
        let i = [last, 0, last / 2, 1][k % 4] - if k % 4 == 0 { k } else { 0 };
        ms.push(timed(move |a| a.activate_at(i), located)?);
        if call(|a| a.active)? != i {
            return Err("沒有切換到指定的測試頁籤".into());
        }
    }
    ms.sort_by(f64::total_cmp);
    r.check("切換頁籤到畫面完成，40 次中最長", ms[ms.len() - 1], "毫秒", 50.0);
    r.line(&format!("參考  切換中位數 {:.1} 毫秒", median(ms.clone())));

    let before = call(|a| a.strip.layouts_made)?;
    let hwnd = call(|a| a.hwnd.0 as isize)?;
    stall()?;
    for i in 0..200 {
        continuing()?;
        input(HWND(hwnd as _), 2 * (i / 25 % 2) + 1)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    std::thread::sleep(Duration::from_millis(200));
    let (scrolling, _) = stall()?;
    r.check("捲動期間畫面最長停頓", scrolling, "毫秒", 50.0);
    type_keys(r, "200 個頁籤時", files, text.len() as u64, 0)?;
    r.fact("打字與捲動時頁籤列沒有重新排版", call(|a| a.strip.layouts_made)? == before);
    Ok(())
}

/// The threads this program has now.
fn threads() -> Result<usize, String> {
    let me = unsafe { GetCurrentProcessId() };
    let all = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }.map_err(|e| e.to_string())?;
    let result = count_threads(me, |first| {
        // The system may shrink dwSize, so provide the full size for every call.
        let mut t = THREADENTRY32 { dwSize: size_of::<THREADENTRY32>() as u32, ..Default::default() };
        let next = unsafe { if first { Thread32First(all, &mut t) } else { Thread32Next(all, &mut t) } };
        match next {
            Ok(()) if t.dwSize as usize >= std::mem::offset_of!(THREADENTRY32, th32OwnerProcessID) + size_of::<u32>() => {
                Ok(Some(t.th32OwnerProcessID))
            }
            Ok(()) => Err("執行緒資料不完整".into()),
            Err(e) if !first && e.code() == ERROR_NO_MORE_FILES.to_hresult() => Ok(None),
            Err(e) => Err(format!("無法列舉執行緒（{e}）")),
        }
    });
    let _ = unsafe { CloseHandle(all) };
    result
}

fn count_threads(me: u32, mut next: impl FnMut(bool) -> Result<Option<u32>, String>) -> Result<usize, String> {
    let mut first = true;
    let mut count = 0;
    while let Some(owner) = next(first)? {
        first = false;
        count += usize::from(owner == me);
    }
    if count == 0 { Err("無法確認本程式的執行緒數".into()) } else { Ok(count) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_thread_list_never_counts_as_a_low_result() {
        for index in [0, 1] {
            let mut n = 0;
            let threads = count_threads(10, |first| {
                assert_eq!(first, n == 0);
                if n == index { return Err("failed".into()); }
                n += 1;
                Ok(Some(10))
            });
            assert_eq!(threads, Err("failed".into()));
        }
        assert!(count_threads(10, |_| Ok(None)).is_err());
        let mut owners = [10, 20, 10].into_iter();
        assert_eq!(count_threads(10, |_| Ok(owners.next())), Ok(2));
        assert!(threads().unwrap() > 0);
    }

    #[test]
    fn an_unsettled_batch_keeps_its_tabs_and_never_restores_a_cleared_list() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.recent_files.add(Path::new("before.txt"));
        let recent = a.recent_files.clone();
        a.recent_files.clear();
        let file = PathBuf::from("sample.txt");
        a.tab_mut().buf.path = Some(file.clone());
        a.stats.typing = Some(KeyFrames::new((a.id(), a.tab().buf.token), 0));
        assert!(!close_samples(&mut a, [file.clone()].into_iter().collect(), recent.clone()));
        assert_eq!(a.tab().file(), Some(&file));
        restore_recent(&mut a, recent);
        assert!(a.recent_files.files.is_empty());
    }

    #[test]
    fn selected_folders_and_opened_files_use_the_same_spelling() {
        for raw in [r".\samples\..\example", r"C:\example", r"\\?\C:\example"] {
            let dir = measurement_folder(Path::new(raw)).unwrap();
            assert!(dir.is_absolute());
            let folder = dir.join(FOLDER).join(SUB);
            let path = folder.join(name(7));
            let opened = files::disk_path(&path).unwrap();
            assert!(opened.starts_with(&folder));
            assert_eq!(opened, path);
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.tab_mut().buf.path = Some(opened.clone());
            assert!(finish_sample(&mut a, std::slice::from_ref(&path)));
            assert!(a.tab().buf.is_blank());
            a.tab_mut().buf.path = Some(opened);
            assert!(close_samples(&mut a, [path].into_iter().collect(), Default::default()));
            assert!(a.tab().buf.is_blank());
        }
        assert!(measurement_folder(Path::new(r"\\.\pipe\invalid")).is_err());
    }

    #[test]
    fn aborting_a_batch_releases_its_frame_wait_even_when_no_file_opened() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.stats.want = Some(|_, _| false);
        assert!(close_samples(&mut a, Default::default(), Default::default()));
        assert!(a.stats.want.is_none());
    }

    #[test]
    fn closing_measurement_tabs_keeps_history_and_reports_both_errors() {
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        a.tab_mut().buf.doc.edit(0, 0, b"kept", 0, fastedit_core::EditKind::Single);
        let first = a.id();
        a.remove_tabs(&[first], first);
        assert!(!a.closed.is_empty());
        a.recent_files.add(Path::new("before.txt"));
        let recent = a.recent_files.clone();
        let path = PathBuf::from("sample.txt");
        a.tab_mut().buf.path = Some(path.clone());
        a.recent_files.add(&path);
        assert!(close_samples(&mut a, [path].into_iter().collect(), recent.clone()));
        assert!(matches!(a.closed.pop(), Some((_, fastedit_core::shelf::Content::Kept(text))) if text == b"kept"));
        assert!(a.closed.is_empty());
        assert_eq!(a.recent_files, recent);
        let error = finish_batch(Err("primary".into()), Ok(true), Err(io::Error::other("cleanup"))).unwrap_err();
        assert!(error.starts_with("primary") && error.contains("cleanup"));
    }
}
