//! Restore through the real disk store and the window's normal startup path.
use super::{
    call, files, remote, stall, timed, App, Duration, Enc, File, Instant, OpenOptions, Path, PathBuf, Report, State, COUNT,
    FILES,
};
use crate::files::{store, Stamp};
use crate::memory::Parked;
use fastedit_core::session::{Entry, Session};
use fastedit_core::settings::Settings;
use fastedit_core::Access;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::os::windows::fs::OpenOptionsExt;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
};

// Far enough along to require revealing the tab. Neither end is the right answer.
const ACTIVE: usize = COUNT - 13;

pub(super) fn run(r: &mut Report, dir: &Path) -> Result<(), String> {
    if remote(dir) {
        r.line("工作階段還原量測只在本機磁碟執行。");
        return Ok(());
    }
    r.head(&format!("從磁碟還原 {COUNT} 個頁籤"));
    let dir = files::disk_path(dir).map_err(|e| e.to_string())?;
    let base = dir.join(format!("fe-session-{}", files::unique()));
    fs::create_dir(&base).map_err(|e| e.to_string())?;
    let mut owned = vec![];
    let result = prepare(&base, &mut owned)
        .map_err(|e| e.to_string())
        .and_then(|(_handles, paths)| measure(r, dir.join(FILES[7]), base.clone(), paths));
    // Even on failure, only touch our own store files and empty directories.
    if let Err(e) = cleanup(&base, owned) {
        r.fact(&format!("工作階段量測暫存清理失敗（{e}）"), false);
    }
    result
}

fn content(n: usize) -> String {
    format!("file {n:03}  工作階段還原\r\n第二行\r\n")
}

fn prepare(base: &Path, owned: &mut Vec<(PathBuf, Stamp)>) -> io::Result<(Vec<File>, Vec<PathBuf>)> {
    let mut session = Session { active: ACTIVE, ..Default::default() };
    let (mut handles, mut paths) = (vec![], vec![]);
    for n in 0..COUNT {
        let path = base.join(format!("還原-{n:03}.txt"));
        // Prevent even a successful header read of any background document.
        // Windows deletes exactly the files created here when handles close.
        let mut f = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .share_mode(if n == ACTIVE { FILE_SHARE_READ.0 } else { 0 })
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE.0)
            .open(&path)?;
        let text = content(n);
        f.write_all(text.as_bytes())?;
        f.sync_data()?;
        session.tabs.push(Entry {
            path: Some(path.to_str().ok_or(io::ErrorKind::InvalidInput)?.into()),
            stamp: Some(Stamp::of(&f)?.into()),
            enc: Some(Enc::Utf8),
            digest: Some(crate::memory::sha256(text.as_bytes())?),
            crlf: true,
            untitled: 1,
            caret: 8,
            anchor: 5,
            ..Default::default()
        });
        paths.push(path);
        handles.push(f);
    }
    // Create the lock exclusively before the store opens it for reuse.
    let app = base.join("FastEdit");
    let state = app.join(store::FOLDER);
    fs::create_dir(app)?;
    fs::create_dir(&state)?;
    let mut remember = |name: &str| -> io::Result<()> {
        let path = state.join(name);
        let stamp = Stamp::peek(&path)?;
        owned.push((path, stamp));
        Ok(())
    };
    drop(File::create_new(state.join(store::LOCK))?);
    remember(store::LOCK)?;
    let mut store = store::Store::at(base.to_owned())?;
    let initial = store.load();
    // There must be exactly our own lease, not even an unreadable older file.
    let names = fs::read_dir(&state)?.map(|e| e.map(|f| f.file_name())).collect::<io::Result<Vec<_>>>()?;
    if !initial.warning.is_empty() || !store.needs_settings() || names.len() != 1 || names[0] != store::LOCK {
        return Err(io::Error::other("量測資料夾已有工作階段或設定，已保留"));
    }
    store.write_session(&session)?;
    remember(store::SLOTS[0])?;
    store.write_settings(&Settings { recent: false, ..Default::default() })?;
    remember(store::SETTINGS)?;
    drop(store);
    Ok((handles, paths))
}

fn ready(a: &App) -> bool {
    let t = a.tab();
    a.tabs.len() == COUNT
        && a.active == ACTIVE
        && t.buf.state == State::Ready
        && t.buf.parked.is_none()
        && t.buf.wanted.is_none()
        && t.buf.path.is_some()
        && !t.buf.source.is_empty()
        && t.view.pending() == 0
        && !t.view.rows.is_empty()
        && a.strip.all_laid_out(&a.tabs)
        && a.strip.rect_of(t.id).is_some()
}

fn measure(r: &mut Report, previous: PathBuf, base: PathBuf, paths: Vec<PathBuf>) -> Result<(), String> {
    // Only the file made by sharing() should remain in this window.
    // Never empty a tab that has changed since the benchmark started.
    let saved = call(move |a| {
        let t = a.tab();
        if a.tabs.len() != 1
            || a.unsaved()
            || t.view.comp.is_some()
            || t.view.pending() != 0
            || t.buf.wanted.is_some()
            || t.mark != Default::default()
            || (!t.buf.is_blank() && t.buf.path.as_ref() != Some(&previous))
        {
            return None;
        }
        a.new_file(a.id());
        Some((std::mem::take(&mut a.recent_files), a.strip.single, a.gfx.font_size))
    });
    let Some((recent, single, font_size)) = saved else {
        r.fact("此視窗另有內容，未量測還原。請用 --bench 在獨立視窗執行", false);
        return Ok(());
    };
    stall();
    // timed() starts before opening the store. draw::paint only records
    // stats.shown after a complete frame meeting all the conditions above.
    let elapsed = timed(move |a| a.begin_session(Some(base)), |a, visible| visible && ready(a));
    let (pause, detail) = stall();
    let ours: HashSet<_> = paths.iter().cloned().collect();
    let (order, unread, loaded, settings, cleared) = call(move |a| {
        let order = ready(a) && a.tabs.iter().zip(&paths).all(|(t, p)| t.buf.path.as_ref() == Some(p));
        let unread = a
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| {
                let b = &t.buf;
                *i != ACTIVE
                    && matches!(b.parked, Some(Parked::Session(_)))
                    && b.wanted.is_none()
                    && b.opening == 0
                    && b.source.is_empty()
                    && b.doc.snapshot().is_empty()
            })
            .count();
        let t = a.tab();
        let snap = t.buf.doc.snapshot();
        let expected = content(ACTIVE);
        let loaded = (t.view.anchor, t.view.caret) == (5, 8)
            && snap.len() == expected.len() as u64
            && snap.read(0, snap.len(), Access::Cached).as_deref() == Some(expected.as_bytes());

        let settings = !a.recent_files.on;
        a.stats.want = None;
        a.end_session_measurement();
        let ids: Vec<_> = a
            .tabs
            .iter()
            .filter(|t| {
                t.file().is_some_and(|p| ours.contains(p))
                    && !t.buf.doc.dirty()
                    && !t.buf.saving
                    && t.view.comp.is_none()
                    && !t.view.pending_edits()
            })
            .map(|t| t.id)
            .collect();
        let closed = std::mem::take(&mut a.closed);
        a.remove_tabs(&ids, a.id());
        a.closed = closed;
        a.recent_files = recent;
        if single != a.strip.single {
            a.strip.set_single(single);
        }
        if font_size != a.gfx.font_size {
            a.zoom(font_size - a.gfx.font_size);
        }
        (order, unread, loaded, settings, a.tabs.len() == 1 && a.tab().buf.is_blank())
    });
    r.check("還原期間畫面最長停頓", pause, "毫秒", 50.0);
    r.line(&format!("參考  最長停頓的細節：{detail}"));
    r.fact("已依設定檔關閉最近開啟紀錄", settings);
    r.fact("全部頁籤順序正確且前景頁籤可見", order);
    r.fact("前景內容與選取位置正確", loaded);
    r.fact(&format!("背景頁籤未讀檔 {unread} 份，共 {} 份", COUNT - 1), unread == COUNT - 1);
    r.fact("量測頁籤已清理", cleared);
    match elapsed {
        Ok(ms) => r.check("讀取工作階段至全部頁籤排版及前景檔案首個完整畫面", ms, "毫秒", 500.0),
        Err(e) => r.fact(&format!("工作階段還原未完成（{e}）"), false),
    }
    if !cleared {
        return Err("量測後仍有頁籤需要保留，已停止後續量測".into());
    }
    Ok(())
}

// The worker can still be letting go of the lock or the document source.
fn retry(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let since = Instant::now();
    loop {
        match action() {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) if since.elapsed() < Duration::from_secs(1) => std::thread::sleep(Duration::from_millis(10)),
            result => return result,
        }
    }
}

fn cleanup(base: &Path, owned: Vec<(PathBuf, Stamp)>) -> io::Result<()> {
    for (path, stamp) in owned.into_iter().rev() {
        retry(|| {
            let file = OpenOptions::new()
                .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)?;
            if stamp.id.1 == 0 || Stamp::of(&file)? != stamp {
                return Err(io::Error::other("量測檔案身分不符，已保留"));
            }
            files::delete(&file)
        })?;
    }
    let app = base.join("FastEdit");
    retry(|| fs::remove_dir(app.join(store::FOLDER)))?;
    retry(|| fs::remove_dir(&app))?;
    retry(|| fs::remove_dir(base))
}
