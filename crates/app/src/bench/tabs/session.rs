//! Restore through the real disk store and the window's normal startup path.
use super::{
    call, files, remote, retry_cleanup, stall, timed, App, Enc, File, OpenOptions, Path, PathBuf, Report, State, COUNT,
    SampleDir, FILES,
};
use crate::files::{store, Stamp};
use crate::memory::Parked;
use fastedit_core::session::{Entry, Session};
use fastedit_core::settings::Settings;
use fastedit_core::Access;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_DELETE_ON_CLOSE, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_GENERIC_WRITE, FILE_READ_ATTRIBUTES, FILE_SHARE_READ,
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
    let mut owned = Owned::default();
    owned.dirs.push(SampleDir::create(&base).map_err(|e| e.to_string())?);
    let result = prepare(&base, &mut owned)
        .map_err(|e| e.to_string())
        .and_then(|(_handles, paths)| measure(r, dir.join(FILES[7]), base.clone(), paths));
    // Even on failure, only touch our own store files and empty directories.
    finish_session(r, result, cleanup(owned))
}

fn finish_session(r: &mut Report, result: Result<(), String>, cleaned: io::Result<()>) -> Result<(), String> {
    let Err(e) = cleaned else { return result };
    let error = format!("工作階段量測暫存清理失敗（{e}）");
    r.fact(&error, false);
    Err(match result {
        Ok(()) => error,
        Err(primary) => format!("{primary}\r\n{error}"),
    })
}

fn content(n: usize) -> String {
    format!("file {n:03}  工作階段還原\r\n第二行\r\n")
}

#[derive(Default)]
struct Owned {
    dirs: Vec<SampleDir>,
    files: Vec<(PathBuf, Stamp)>,
}

/// Record identity from the exclusive creating handle. If identification or
/// writing fails, only that handle may delete the incomplete fixture.
fn write_record(owned: &mut Owned, path: &Path, bytes: &[u8], identify: impl FnOnce(&File) -> io::Result<Stamp>) -> io::Result<()> {
    write_record_with(owned, path, bytes, identify, Stamp::peek)
}

fn write_record_with(
    owned: &mut Owned, path: &Path, bytes: &[u8],
    identify: impl FnOnce(&File) -> io::Result<Stamp>, peek: impl FnOnce(&Path) -> io::Result<Stamp>,
) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).share_mode(0)
        .access_mode((FILE_GENERIC_WRITE | FILE_READ_ATTRIBUTES | DELETE).0).open(path)?;
    let made = f.write_all(bytes).and_then(|_| f.sync_all()).and_then(|_| identify(&f))
        .and_then(|stamp| super::identifiable(stamp).then_some(stamp).ok_or_else(|| io::Error::other("無法辨識量測紀錄")));
    let stamp = match made {
        Ok(stamp) => stamp,
        Err(e) => {
            files::delete(&f)?;
            return Err(e);
        }
    };
    drop(f);
    // Last-write time can settle when the writer closes. Never adopt a
    // different file at the same name when taking the final timestamp.
    let finished = peek(path)?;
    if !super::same_file(stamp, finished) || finished.len != bytes.len() as u64 {
        return Err(io::Error::other("量測紀錄身分不符，已保留"));
    }
    owned.files.push((path.to_owned(), finished));
    Ok(())
}

fn prepare(base: &Path, owned: &mut Owned) -> io::Result<(Vec<File>, Vec<PathBuf>)> {
    let mut session = Session { active: ACTIVE, ..Default::default() };
    let (mut handles, mut paths) = (vec![], vec![]);
    for n in 0..COUNT {
        super::continuing().map_err(io::Error::other)?;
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
    owned.dirs.push(SampleDir::create(&app)?);
    owned.dirs.push(SampleDir::create(&state)?);
    write_record(owned, &state.join(store::LOCK), &[], Stamp::of)?;
    let mut store = store::Store::at(base.to_owned())?;
    let initial = store.load();
    // There must be exactly our own lease, not even an unreadable older file.
    let names = fs::read_dir(&state)?.map(|e| e.map(|f| f.file_name())).collect::<io::Result<Vec<_>>>()?;
    if !initial.warning.is_empty() || !store.needs_settings() || names.len() != 1 || names[0] != store::LOCK {
        return Err(io::Error::other("量測資料夾已有工作階段或設定，已保留"));
    }
    // Same initial generation and encoders as Store. Keep its lease and
    // directory pins while seeding, then read back through the real store.
    let settings = Settings { recent: false, ..Default::default() };
    write_record(owned, &state.join(store::SLOTS[0]), &session.encode_generation(1)?, Stamp::of)?;
    write_record(owned, &state.join(store::SETTINGS), &settings.try_encode()?, Stamp::of)?;
    let check = store.load();
    if !check.warning.is_empty() || !check.notice.is_empty() || check.settings_unavailable
        || store.needs_settings() || check.session != session || check.settings != settings
    {
        return Err(io::Error::other("工作階段量測初始資料核對失敗"));
    }
    drop(store);
    Ok((handles, paths))
}

fn ready(a: &App) -> bool {
    let t = a.tab();
    a.tabs.len() == COUNT
        && a.active == ACTIVE
        && t.buf.state == State::Ready
        && t.buf.parked.is_none()
        && t.buf.wanted().is_none()
        && t.buf.path.is_some()
        && !t.buf.source.is_empty()
        && t.view.pending() == 0
        && !t.view.rows.is_empty()
        && a.strip.all_laid_out(&a.tabs)
        && a.strip.rect_of(t.id).is_some()
}

fn measure(r: &mut Report, previous: PathBuf, base: PathBuf, paths: Vec<PathBuf>) -> Result<(), String> {
    measure_with(r, previous, paths, || {
        stall()?;
        // timed() starts before opening the store. Only a complete frame
        // meeting all the conditions above sets stats.shown.
        let elapsed = timed(move |a| a.begin_session(Some(base)), |a, visible| visible && ready(a));
        sample_timing(elapsed, stall())
    })
}

type Timing = (Result<f64, String>, (f64, String));

fn sample_timing(elapsed: Result<f64, String>, stall: Result<(f64, String), String>) -> Result<Timing, String> {
    match stall {
        Ok(stall) => Ok((elapsed, stall)),
        Err(why) => Err(combine(elapsed.err(), why)),
    }
}

fn combine(first: Option<String>, second: String) -> String {
    if let Some(first) = first { format!("{first}\r\n{second}") } else { second }
}

fn measure_with(
    r: &mut Report, previous: PathBuf, paths: Vec<PathBuf>, sample: impl FnOnce() -> Result<Timing, String>,
) -> Result<(), String> {
    // Only the file made by sharing() should remain in this window.
    // Never empty a tab that has changed since the benchmark started.
    let saved = call(move |a| {
        let t = a.tab();
        if a.tabs.len() != 1
            || a.unsaved()
            || t.view.comp.is_some()
            || t.view.pending() != 0
            || t.buf.wanted().is_some()
            || t.mark != Default::default()
            || (!t.buf.is_blank() && t.buf.path.as_ref() != Some(&previous))
        {
            return None;
        }
        a.new_file(a.id());
        let recent = std::mem::take(&mut a.recent_files);
        a.recent_files.set_on(true);
        Some((recent, a.strip.single, a.gfx.font_size))
    })?;
    let Some((recent, single, font_size)) = saved else {
        r.fact("此視窗另有內容，未量測還原。請用 --bench 在獨立視窗執行", false);
        return Ok(());
    };
    // Even if either stall sample fails, restore the window before propagating it.
    let observed = sample();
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
                    && b.wanted().is_none()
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

        // Unreadable preferences also disable recent files, with a warning.
        let settings = !a.recent_files.on && a.kept.is_none();
        a.stats.want = None;
        a.end_session_measurement();
        let ids: Vec<_> = a
            .tabs
            .iter()
            .filter(|t| {
                t.file().is_some_and(|p| ours.contains(p))
                    && !t.buf.doc.dirty()
                    && !t.buf.writing()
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
    }).map_err(|e| {
        let primary = match &observed {
            Err(reason) | Ok((Err(reason), _)) => Some(reason.clone()),
            _ => None,
        };
        combine(primary, format!("還原量測視窗失敗（{e}）"))
    })?;
    let retained = "量測後仍有頁籤需要保留，已停止後續量測";
    let (elapsed, (pause, detail)) = observed.map_err(|e| {
        if cleared { e } else { combine(Some(e), retained.into()) }
    })?;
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
        return Err(retained.into());
    }
    Ok(())
}

fn cleanup(owned: Owned) -> io::Result<()> {
    let mut result = Ok(());
    for (path, stamp) in owned.files.into_iter().rev() {
        let removed = retry_cleanup(|| {
            let file = OpenOptions::new()
                .access_mode((DELETE | FILE_READ_ATTRIBUTES).0)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(&path)?;
            if file.metadata()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
                || !super::identifiable(stamp) || Stamp::of(&file)? != stamp
            {
                return Err(io::Error::other("量測檔案身分不符，已保留"));
            }
            files::delete(&file)
        });
        result = result.and(removed);
    }
    result?;
    for dir in owned.dirs.into_iter().rev() {
        dir.remove()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window::{posted_alone, run_posted};
    use windows::Win32::Foundation::HWND;

    #[test]
    fn early_session_cleanup_only_removes_directories_it_created() {
        for levels in 1..=3 {
            let dir = crate::session::tests::Area::new();
            let base = dir.0.join("base");
            let app = base.join("FastEdit");
            let state = app.join(store::FOLDER);
            let mut owned = Owned::default();
            for path in [&base, &app, &state].into_iter().take(levels) {
                owned.dirs.push(SampleDir::create(path).unwrap());
            }
            cleanup(owned).unwrap();
            assert!(!base.exists());
        }
        let dir = crate::session::tests::Area::new();
        let foreign = dir.0.join("existing");
        fs::create_dir(&foreign).unwrap();
        assert!(SampleDir::create(&foreign).is_err());
        assert!(foreign.is_dir());
    }

    #[test]
    fn a_missing_record_stamp_is_cleaned_using_the_creating_handle() {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("record");
        let mut owned = Owned::default();
        assert!(write_record(&mut owned, &path, b"sample", |_| Err(io::Error::other("stamp"))).is_err());
        assert!(!path.exists() && owned.files.is_empty());
        fs::write(&path, b"not ours").unwrap();
        assert!(write_record(&mut owned, &path, b"sample", Stamp::of).is_err());
        cleanup(owned).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"not ours");
    }

    #[test]
    fn an_unconfirmed_or_replaced_record_never_enters_the_cleanup_list() {
        for replaced in [false, true] {
            let dir = crate::session::tests::Area::new();
            let path = dir.0.join("record");
            let mut owned = Owned::default();
            let result = write_record_with(&mut owned, &path, b"sample", Stamp::of, |path| {
                if !replaced {
                    return Err(io::Error::other("unconfirmed"));
                }
                fs::rename(path, dir.0.join("original"))?;
                fs::write(path, b"theirs")?;
                Stamp::peek(path)
            });
            assert!(result.is_err() && owned.files.is_empty());
            cleanup(owned).unwrap();
            assert_eq!(fs::read(path).unwrap(), if replaced { b"theirs" } else { b"sample" });
        }
    }

    #[test]
    fn session_cleanup_failure_is_reported_and_returned_alongside_a_measurement_error() {
        for failed in [false, true] {
            let dir = crate::session::tests::Area::new();
            let mut owned = Owned::default();
            let path = dir.0.join("record");
            write_record(&mut owned, &path, b"sample", Stamp::of).unwrap();
            fs::rename(&path, dir.0.join("original")).unwrap();
            fs::write(&path, b"theirs").unwrap();
            let mut report = Report::default();
            let measured = if failed { Err("primary".into()) } else { Ok(()) };
            let error = finish_session(&mut report, measured, cleanup(owned)).unwrap_err();
            assert_eq!(error.starts_with("primary"), failed);
            assert!(error.contains("量測檔案身分不符"));
            assert!(report.text.contains("未達  工作階段量測暫存清理失敗"));
            assert_eq!(report.bad, 1);
            assert_eq!(fs::read(path).unwrap(), b"theirs");
        }
    }

    #[test]
    fn session_samples_match_real_store_bytes_and_a_second_generation_still_rotates() {
        let dir = crate::session::tests::Area::new();
        let base = dir.0.join("base");
        let mut owned = Owned::default();
        owned.dirs.push(SampleDir::create(&base).unwrap());
        let (held, paths) = prepare(&base, &mut owned).unwrap();
        assert_eq!((held.len(), paths.len()), (COUNT, COUNT));
        let seeded = base.join("FastEdit").join(store::FOLDER);
        let mut reader = store::Store::at(base.clone()).unwrap();
        let loaded = reader.load();
        assert!(loaded.warning.is_empty() && !loaded.settings_unavailable);
        assert_eq!(loaded.session.active, ACTIVE);
        assert_eq!(loaded.session.tabs.len(), COUNT);
        assert!(!loaded.settings.recent);
        drop(reader);

        let real = crate::session::tests::Area::new();
        let state = real.0.join("FastEdit").join(store::FOLDER);
        let mut writer = store::Store::at(real.0.clone()).unwrap();
        writer.load();
        writer.write_session(&loaded.session).unwrap();
        writer.write_settings(&loaded.settings).unwrap();
        for name in [store::SLOTS[0], store::SETTINGS] {
            assert_eq!(fs::read(seeded.join(name)).unwrap(), fs::read(state.join(name)).unwrap());
        }
        let mut second = loaded.session;
        second.active = ACTIVE + 1;
        writer.write_session(&second).unwrap();
        assert_eq!(writer.load().session, second);
        assert_eq!(fs::read(state.join(store::SLOTS[0])).unwrap(), fs::read(seeded.join(store::SLOTS[0])).unwrap());
        assert_eq!(Session::decode_generation(&fs::read(state.join(store::SLOTS[1])).unwrap()).unwrap(), (2, second));
        drop(writer);
        drop(held);
        cleanup(owned).unwrap();
        assert!(!base.exists());
    }

    #[test]
    fn recent_must_change_without_a_session_warning_and_the_original_state_is_restored() {
        let _one = posted_alone();
        for (applied, warning) in [(false, false), (true, true), (true, false)] {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.recent_files.set_on(false);
            let worker = std::thread::spawn(move || {
                let mut r = Report::default();
                measure_with(&mut r, "previous.txt".into(), vec![], || {
                    let enabled = call(move |a| {
                        let enabled = a.recent_files.on;
                        if applied {
                            a.recent_files.set_on(false);
                        }
                        if warning {
                            a.kept = Some("settings unavailable".into());
                        }
                        enabled
                    })?;
                    assert!(enabled);
                    Ok((Ok(1.0), (1.0, String::new())))
                }).unwrap();
                r.text
            });
            run_posted(&mut a, |_| worker.is_finished());
            let text = worker.join().unwrap();
            let status = if applied && !warning { "達標" } else { "未達" };
            assert!(text.contains(&format!("{status}  已依設定檔關閉最近開啟紀錄")));
            assert!(!a.recent_files.on);
        }
    }

    #[test]
    fn a_failed_frame_and_a_failed_stall_sample_both_remain_visible() {
        let error = sample_timing(Err("frame".into()), Err("stall".into())).unwrap_err();
        assert!(error.contains("frame") && error.contains("stall"));
        assert_eq!(sample_timing(Ok(1.0), Err("stall".into())).unwrap_err(), "stall");
        assert_eq!(sample_timing(Err("frame".into()), Ok((0.0, String::new()))).unwrap().0.unwrap_err(), "frame");
    }

    #[test]
    fn a_failed_sample_cannot_hide_a_retained_tab() {
        let _one = posted_alone();
        let mut a = App::new(HWND::default(), 96.0).unwrap();
        let worker = std::thread::spawn(|| {
            measure_with(&mut Report::default(), "previous.txt".into(), vec!["tab.txt".into()], || {
                call(|a| {
                    a.tab_mut().buf.path = Some("tab.txt".into());
                    a.tab_mut().buf.doc.edit(0, 0, b"mine", 0, fastedit_core::EditKind::Single);
                })?;
                Err("stall".into())
            })
        });
        run_posted(&mut a, |_| worker.is_finished());
        let error = worker.join().unwrap().unwrap_err();
        assert!(error.contains("stall") && error.contains("保留"));
        assert!(a.tab().buf.doc.dirty());
    }

    #[test]
    fn failed_stall_samples_still_restore_the_window() {
        let _one = posted_alone();
        for started in [false, true] {
            let mut a = App::new(HWND::default(), 96.0).unwrap();
            a.recent_files.add(Path::new("before.txt"));
            let saved = (a.recent_files.clone(), a.strip.single, a.gfx.font_size);
            let worker = std::thread::spawn(move || {
                measure_with(&mut Report::default(), "previous.txt".into(), vec!["tab.txt".into()], || {
                    if started {
                        call(|a| {
                            a.tab_mut().buf.path = Some("tab.txt".into());
                            a.strip.set_single(!a.strip.single);
                            a.zoom(1.0);
                            a.stats.want = Some(|_, _| false);
                        })?;
                    }
                    Err("stall".into())
                })
            });
            run_posted(&mut a, |_| worker.is_finished());
            assert_eq!(worker.join().unwrap(), Err("stall".into()));
            assert_eq!((a.recent_files.clone(), a.strip.single, a.gfx.font_size), saved);
            assert!(a.stats.want.is_none() && a.tab().buf.is_blank() && a.closed.is_empty());
        }
    }

    #[test]
    fn cleanup_never_deletes_a_replacement_or_an_unidentified_file() {
        let dir = crate::session::tests::Area::new();
        let path = dir.0.join("sample.txt");
        fs::write(&path, b"sample").unwrap();
        let stamp = Stamp::of_path(&path).unwrap();
        let unknown = Stamp { id: (0, 0), identity: None, ..stamp };
        assert!(!super::super::identifiable(unknown));
        assert!(cleanup(Owned { files: vec![(path.clone(), unknown)], ..Default::default() }).is_err());
        fs::rename(&path, dir.0.join("held.txt")).unwrap();
        fs::write(&path, b"replacement").unwrap();
        assert!(cleanup(Owned { files: vec![(path.clone(), stamp)], ..Default::default() }).is_err());
        assert_eq!(fs::read(path).unwrap(), b"replacement");
    }
}
