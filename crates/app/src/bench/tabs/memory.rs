//! A separate batch large enough to force clean tabs out of memory.
use super::{
    call, channel, files, median, own_usage, remote, stall, timed, wait, App, Duration, Instant, OpenOptions, OpenOptionsExt, Path,
    PathBuf, Report, State, Write, FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ, LIMIT,
};
use crate::memory::{Parked, RESIDENT_LIMIT};
use fastedit_core::{Snapshot, Source};
use std::sync::{Arc, Weak};

const COUNT: usize = 100;
const SIZE: usize = (3 << 20) + 37;
const MIB: f64 = 1048576.0;
type Batch = Arc<[(u64, PathBuf)]>;

/// Regenerate the expected bytes a block at a time. The boundaries straddle pages,
/// the last block is short and even the invalid bytes must survive a reload.
fn blocks(n: usize) -> impl Iterator<Item = (u64, Vec<u8>)> {
    const STEP: usize = (64 << 10) + 13;
    (0..SIZE).step_by(STEP).map(move |at| {
        let line = format!("檔案 {n:03}，區段 {:03}，測試內容\r\n", at / STEP);
        let len = STEP.min(SIZE - at);
        let mut bytes = line.as_bytes().repeat(len.div_ceil(line.len()));
        bytes.truncate(len - 1);
        bytes.push(0xff);
        (at as u64, bytes)
    })
}

fn verify(n: usize, snap: &Snapshot) -> Result<(), String> {
    if snap.len() != SIZE as u64 {
        return Err(format!("檔案 {n:03} 長度不符"));
    }
    let mut actual = vec![];
    for (at, expected) in blocks(n) {
        snap.read_into(at, at + expected.len() as u64, &mut actual).map_err(|e| e.to_string())?;
        if actual != expected {
            return Err(format!("檔案 {n:03} 從位元組 {at} 開始的區段不符"));
        }
    }
    Ok(())
}

pub(super) fn run(r: &mut Report, dir: &Path) -> Result<(), String> {
    // Keep the smaller network run within its advertised disk budget.
    if remote(dir) {
        r.line("100 個檔案的記憶體量測只在本機磁碟執行。");
        return Ok(());
    }
    r.head(&format!("{COUNT} 個檔案的記憶體，每個 {SIZE} 位元組"));
    let io = |e: std::io::Error| e.to_string();
    let dir = files::disk_path(dir).map_err(io)?;
    let mut paths = vec![];
    let mut handles = vec![];
    for n in 0..COUNT {
        super::continuing()?;
        let path = dir.join(format!("fe-memory-{n:03}.txt"));
        // Windows removes precisely these files, including after a partial write or
        // a failed measurement. The editor opens for reading with delete sharing.
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(&path)
            .map_err(io)?;
        for (_, block) in blocks(n) {
            f.write_all(&block).map_err(io)?;
        }
        f.sync_data().map_err(io)?;
        handles.push(f);
        paths.push(path);
    }

    // A person's window has long been idle by the time so much is opened in it, and the
    // fonts read. Only the start of this measurement waits for that.
    let waited = Instant::now();
    wait("字型預讀", LIMIT, |_| crate::font_files::done().is_some())?;
    let waited = waited.elapsed().as_secs_f64() * 1e3;
    if let Some((read, took)) = crate::font_files::done() {
        r.line(&format!(
            "參考  字型預讀：{} 個檔案、{:.1} MiB、{:.0} 毫秒（量測前等了 {waited:.0} 毫秒）",
            read.files,
            read.bytes as f64 / MIB,
            took.as_secs_f64() * 1e3
        ));
    }

    // The process-wide high-water mark includes previous measurements of large files.
    // Sample this phase independently, including while the window is busy.
    let (stop, done) = channel::<()>();
    let sampler = std::thread::Builder::new()
        .spawn(move || -> Result<_, String> {
            let (mut working, mut private, mut samples) = (0.0f64, 0.0f64, 0);
            loop {
                let u = own_usage()?;
                working = working.max(u.working);
                private = private.max(u.private);
                samples += 1;
                if !matches!(done.recv_timeout(Duration::from_millis(5)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                    return Ok((working, private, samples));
                }
            }
        })
        .map_err(io)?;
    let result = open_and_measure(r, paths);
    drop(stop);
    let sampling = sampler.join().unwrap_or_else(|_| Err("記憶體取樣中斷".into()))
        .map(|(working, private, samples)| {
            r.line(&format!("參考  本階段取樣 {samples} 次，工作集峰值 {working:.1} MiB、私有記憶體峰值 {private:.1} MiB"));
        });
    finish_phase(r, result, sampling)
}

// Keep the measurement error as the cause while also recording a failed
// cleanup or sampler. A failure on its own must still fail the measurement.
fn finish_phase(r: &mut Report, result: Result<(), String>, follow_up: Result<(), String>) -> Result<(), String> {
    if let (Err(_), Err(e)) = (&result, &follow_up) {
        r.fact(&format!("記憶體量測另有錯誤（{e}）"), false);
    }
    result.and(follow_up)
}

fn open_and_measure(r: &mut Report, paths: Vec<PathBuf>) -> Result<(), String> {
    stall()?;
    let start = Instant::now();
    let (home, recent, tabs, added, before) = call(move |a| {
        if paths.iter().any(|p| a.holder_path(p).is_some()) {
            return Err("已有頁籤使用量測檔名");
        }
        let (home, first) = (a.id(), a.tabs.len());
        let recent = a.recent_files.clone();
        a.new_tab();
        if a.tabs.len() == first { return Err("無法建立量測頁籤"); }
        let before = super::open_batch(a, paths.clone());
        let (tabs, added) = identify_batch(a, first, paths);
        Ok((home, recent, tabs, added, before))
    })??;
    let result = measure(r, start, tabs.clone(), before);
    let cleanup = call(move |a| {
        let result = close_batch(a, home, &tabs, &added);
        super::restore_recent(a, recent);
        result
    }).and_then(|result| result).map_err(|e| format!("記憶體量測頁籤清理失敗（{e}）"));
    finish_phase(r, result, cleanup)
}

// A refused or reordered open must not assign all later paths to the wrong
// tabs. Only associate a requested name with an actual newly opened tab.
fn identify_batch(a: &App, first: usize, paths: Vec<PathBuf>) -> (Batch, Vec<u64>) {
    let added: Vec<_> = a.tabs[first..].iter().map(|t| t.id).collect();
    let mut by_path: std::collections::HashMap<_, _> = a.tabs[first..].iter()
        .filter_map(|t| t.file().map(|p| (p, t.id))).collect();
    let tabs: Batch = paths.into_iter().filter_map(|p| by_path.remove(&p).map(|id| (id, p))).collect();
    (tabs, added)
}

fn close_batch(a: &mut App, home: u64, tabs: &Batch, added: &[u64]) -> Result<(), String> {
    a.stats.want = None;
    let mut ids = vec![];
    for (id, path) in tabs.iter() {
        let Some(i) = a.at(*id) else { continue };
        let t = &a.tabs[i];
        if t.file() == Some(path) && super::can_clear(t, None) && t.view.comp.is_none() {
            ids.push(*id);
        }
    }
    super::remove_samples(a, &ids, home);
    let remaining = added.iter().filter(|id| a.at(**id).is_some()).count();
    if remaining > 0 {
        return Err(format!("仍有 {remaining} 個頁籤無法確認或有修改，已保留"));
    }
    Ok(())
}

/// Count only this batch. Another tab may have changes that must stay in memory.
fn footprint(a: &App, tabs: &Batch) -> Result<(usize, u64), String> {
    let (mut parked, mut bytes) = (0, 0);
    for (n, (id, path)) in tabs.iter().enumerate() {
        let i = a.at(*id).ok_or_else(|| format!("找不到頁籤 {n:03}"))?;
        let b = &a.tabs[i].buf;
        if b.path.as_ref() != Some(path) || b.wanted().is_some() {
            return Err(format!("頁籤 {n:03} 的路徑或載入狀態不符"));
        }
        if b.source.in_memory() {
            bytes += b.source.len();
        }
        if let Some(why) = b.parked {
            if !b.source.is_empty() || !b.doc.snapshot().is_empty() {
                return Err(format!("頁籤 {n:03} 仍保留內容"));
            }
            // A header-only tab is not evidence of releasing previously loaded bytes.
            parked += usize::from(matches!(why, Parked::Verified(_)));
        } else if b.state != State::Ready || !b.source.in_memory() || b.source.len() != SIZE as u64 {
            return Err(format!("頁籤 {n:03} 未完整載入"));
        }
    }
    Ok((parked, bytes))
}

/// Leave no snapshot behind when switching. The weak reference lets us check
/// that the original source actually went away, even if the tab looks empty.
fn visit(tabs: &Batch, n: usize, most: &mut u64) -> Result<(f64, u64, Weak<Source>), String> {
    let id = tabs[n].0;
    let ms = timed(
        move |a| a.activate(id),
        |a, visible| {
            let t = a.tab();
            visible && t.buf.parked.is_none() && t.buf.wanted().is_none() && t.buf.state == State::Ready && t.view.pending() == 0
        },
    )?;
    let batch = tabs.clone();
    let (snap, token, source, bytes) = call(move |a| {
        let (_, bytes) = footprint(a, &batch)?;
        let b = &a.tab().buf;
        if a.id() != id || b.path.as_ref() != Some(&batch[n].1) || b.parked.is_some() {
            return Err(format!("未切回頁籤 {n:03}"));
        }
        Ok((b.doc.snapshot().clone(), b.token, Arc::downgrade(&b.source), bytes))
    })??;
    *most = (*most).max(bytes);
    // Blocking reads and the comparison stay on the measurement thread.
    verify(n, &snap)?;
    Ok((ms, token, source))
}

/// Read the parked state and the matching sources in one window job. A
/// source that vanished from a resident tab cannot count for a parked one.
fn release_sample(a: &App, tabs: &Batch, first: &[(u64, Weak<Source>)]) -> Result<(usize, usize, u64), String> {
    let (parked, bytes) = footprint(a, tabs)?;
    if first.len() != tabs.len() {
        return Err("原始來源份數不符".into());
    }
    let mut freed = 0;
    for ((id, _), (_, original)) in tabs.iter().zip(first) {
        let i = a.at(*id).ok_or("找不到量測頁籤")?;
        let b = &a.tabs[i].buf;
        if matches!(b.parked, Some(Parked::Verified(_))) {
            freed += usize::from(original.strong_count() == 0);
        } else if !original.ptr_eq(&Arc::downgrade(&b.source)) {
            return Err("未暫放的頁籤已變更來源".into());
        }
    }
    Ok((parked, freed, bytes))
}

fn measure(r: &mut Report, start: Instant, tabs: Batch, before: super::Activity) -> Result<(), String> {
    if tabs.len() != COUNT {
        return Err(format!("只建立了 {} 個頁籤", tabs.len()));
    }
    let batch = tabs.clone();
    wait("100 個檔案載入與索引", LIMIT, move |a| {
        a.frame_complete
            && a.stats.shown.is_some()
            && batch.iter().all(|(id, _)| {
                a.at(*id).is_none_or(|i| {
                    let b = &a.tabs[i].buf;
                    b.wanted().is_none() && (b.parked.is_some() || !matches!(b.state, State::Loading | State::Copying))
                })
            })
    })?;
    let batch = tabs.clone();
    let (_, mut most) = call(move |a| footprint(a, &batch))??;
    r.line(&format!("參考  一次開啟至背景工作完成 {:.0} 毫秒，常駐內容 {:.1} MiB", start.elapsed().as_secs_f64() * 1e3, most as f64 / MIB));
    super::opening_report(r, before)?;

    // An inactive tab can be parked before being read. Load each one first,
    // so that first reads can never be counted as successful reloads.
    let mut first = vec![];
    for n in 0..COUNT {
        let (_, token, source) = visit(&tabs, n, &mut most)?;
        first.push((token, source));
    }
    let first = Arc::new(first);
    let since = Instant::now();
    let (parked, freed, bytes) = loop {
        super::continuing()?;
        let (batch, originals) = (tabs.clone(), first.clone());
        let sample = call(move |a| release_sample(a, &batch, &originals))??;
        // The final reference can still be on the background release queue.
        if sample.0 == sample.1 || since.elapsed() >= Duration::from_secs(5) {
            break sample;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let u = own_usage()?;
    r.line(&format!(
        "參考  全部逐一載入後，常駐內容 {:.1} MiB、工作集 {:.1} MiB、私有記憶體 {:.1} MiB",
        bytes as f64 / MIB,
        u.working,
        u.private
    ));
    r.fact(&format!("背景頁籤已釋放 {freed} 份內容，與暫放的 {parked} 份相符"), parked > 0 && freed == parked);
    let mut ms = vec![];
    let mut reloaded = 0;
    for (n, (old, source)) in first.iter().enumerate() {
        let (elapsed, token, _) = visit(&tabs, n, &mut most)?;
        ms.push(elapsed);
        if source.strong_count() == 0 {
            if *old == token {
                return Err(format!("頁籤 {n:03} 釋放後沒有重讀"));
            }
            reloaded += 1;
        }
    }
    r.fact(&format!("逐位元組核對 {COUNT} 份內容，切回時自動重讀 {reloaded} 份"), reloaded >= parked && reloaded > 0);
    r.check("開啟與逐次切換完成後的常駐內容最大值", most as f64 / MIB, "MiB", RESIDENT_LIMIT as f64 / MIB);
    let longest = ms.iter().copied().fold(0.0, f64::max);
    r.line(&format!("參考  切換至內容載入且畫面完成，中位數 {:.1} 毫秒、最長 {longest:.1} 毫秒", median(ms)));
    let (pause, detail) = stall()?;
    r.check("切換與重讀期間畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_measurement_and_follow_up_failures_are_reported() {
        for secondary in ["cleanup", "sampler"] {
            let mut r = Report::default();
            let result = finish_phase(&mut r, Err("content".into()), Err(secondary.into()));
            assert_eq!(result.unwrap_err(), "content");
            assert!(r.text.contains(secondary) && r.bad == 1);
            assert_eq!(finish_phase(&mut r, Ok(()), Err(secondary.into())), Err(secondary.into()));
            assert_eq!(finish_phase(&mut r, Err("content".into()), Ok(())), Err("content".into()));
            assert!(finish_phase(&mut r, Ok(()), Ok(())).is_ok());
        }
    }

    #[test]
    fn identify_by_path_keeps_foreign_or_changed_tabs_and_reports_them() {
        let mut a = App::new(windows::Win32::Foundation::HWND::default(), 96.0).unwrap();
        let home = a.id();
        let mut ids = vec![];
        for name in ["c.txt", "a.txt", "other.txt"] {
            a.new_tab();
            ids.push(a.id());
            a.tab_mut().buf.path = Some(name.into());
        }
        let (tabs, added) = identify_batch(&a, 1, ["a.txt", "missing.txt", "c.txt"].map(PathBuf::from).into());
        assert_eq!(tabs.iter().map(|t| t.0).collect::<Vec<_>>(), [ids[1], ids[0]]);
        a.tabs[1].buf.doc.edit(0, 0, b"mine", 0, fastedit_core::EditKind::Single);
        let error = close_batch(&mut a, home, &tabs, &added).unwrap_err();
        assert!(error.contains("2 個頁籤"));
        assert_eq!(a.tabs.iter().map(|t| t.id).collect::<Vec<_>>(), [home, ids[0], ids[2]]);
        assert!(a.tabs[1].buf.doc.dirty() && a.closed.is_empty() && a.recent_files.files.is_empty());
    }

    #[test]
    fn released_sources_must_belong_to_the_tabs_parked_in_the_same_sample() {
        let mut a = App::new(windows::Win32::Foundation::HWND::default(), 96.0).unwrap();
        let mut entries = Vec::new();
        let mut first = Vec::new();
        for i in 0..2 {
            if i != 0 {
                a.new_tab();
            }
            let p = PathBuf::from(format!("{i}.txt"));
            let t = a.tab_mut();
            t.buf.path = Some(p.clone());
            t.buf.source = Source::from_bytes(vec![b'a'; SIZE], fastedit_core::Enc::Utf8);
            t.buf.state = State::Ready;
            entries.push((t.id, p));
            first.push((t.buf.token, Arc::downgrade(&t.buf.source)));
        }
        let tabs: Batch = entries.into();
        let park = |t: &mut crate::tab::Tab| {
            t.buf.parked = Some(Parked::Verified([0; 32]));
            t.buf.source = Source::from_bytes(vec![], fastedit_core::Enc::Utf8);
        };
        let held = a.tabs[0].buf.source.clone();
        park(&mut a.tabs[0]);
        assert_eq!(release_sample(&a, &tabs, &first).unwrap(), (1, 0, SIZE as u64));
        let mut swapped = first.clone();
        swapped[1].1 = Weak::new();
        assert!(release_sample(&a, &tabs, &swapped).is_err());
        park(&mut a.tabs[1]);
        assert_eq!(release_sample(&a, &tabs, &first).unwrap(), (2, 1, 0));
        drop(held);
        assert_eq!(release_sample(&a, &tabs, &first).unwrap(), (2, 2, 0));
    }

    #[test]
    fn blocks_cover_the_tail_even_when_page_and_block_boundaries_differ() {
        let mut total = 0;
        let mut last = 0;
        for (offset, bytes) in blocks(1) {
            assert_eq!(offset, total as u64);
            assert_eq!(bytes.last(), Some(&0xff));
            total += bytes.len();
            last = bytes.len();
        }
        assert_eq!(total, SIZE);
        assert_eq!(last, SIZE % ((64 << 10) + 13));
        assert_ne!(last, 0);
    }
}
