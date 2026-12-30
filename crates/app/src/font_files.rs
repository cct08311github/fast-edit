//! The first time after a restart that a glyph of some font is drawn, DirectWrite reads
//! the font's file from the disk inside EndDraw, and the screen waits for it. So the files
//! the window is likely to draw from are read once in the background, which leaves them
//! in the system's cache. Nothing of them is kept.
use std::collections::HashSet;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

// A single unavailable family, face, or file must not discard other
// paths. Preserve input order so the interface fonts keep priority.
fn available_paths<T, E>(entries: impl IntoIterator<Item = Result<T, E>>) -> Vec<PathBuf>
where
    T: IntoIterator<Item = PathBuf>,
{
    entries.into_iter().filter_map(Result::ok).flatten().collect()
}

/// No more than this is read in all.
const LIMIT: u64 = 64 << 20;

#[derive(Clone, Copy, Default)]
#[cfg_attr(not(any(test, feature = "bench")), allow(dead_code))]
pub struct Summary {
    pub files: usize,
    pub bytes: u64,
}

/// Reads each file once, through one buffer. A file that cannot be opened or read, or that
/// would go past the limit, is passed over: nothing depends on this having worked.
fn read_through(paths: impl IntoIterator<Item = PathBuf>, open: impl Fn(&Path) -> Option<File>, limit: u64) -> Summary {
    let (mut seen, mut buffer, mut done) = (HashSet::new(), vec![0; 1 << 20], Summary::default());
    for path in paths {
        // Windows names one file whatever the case.
        if !seen.insert(path.to_string_lossy().to_lowercase()) {
            continue;
        }
        let Some(file) = open(&path) else { continue };
        let Ok(length) = file.metadata().map(|m| m.len()) else { continue };
        if length > limit - done.bytes {
            continue;
        }
        // One that grows meanwhile is not followed.
        let mut file = file.take(length);
        loop {
            match file.read(&mut buffer) {
                Ok(0) => {
                    done.files += 1;
                    break;
                }
                Ok(n) => done.bytes += n as u64,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    }
    done
}

fn first(started: &AtomicBool, f: impl FnOnce()) {
    if !started.swap(true, Ordering::Relaxed) {
        f();
    }
}

#[cfg(windows)]
pub use system::start;
#[cfg(all(windows, feature = "bench"))]
pub use system::done;

#[cfg(windows)]
mod system {
    use super::*;
    use crate::gfx::{body_format, ui_format};
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;
    use windows::core::{Interface, IUnknown, IUnknown_Vtbl, Result, BOOL, GUID, HRESULT};
    use windows::Win32::Foundation::{E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER, S_OK};
    use windows::Win32::Graphics::DirectWrite::*;

    /// What the window draws: names, rows and its own words.
    const SAMPLE: &str = concat!(
        "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 !\"#$%&'()*+,-./:;<=>?@[\\]^_`{|}~ ",
        "繁體中文檔案開啟儲存搜尋取代區段測試內容第行字頁籤設定關閉唯讀變更 ",
        "简体中文档开启储存搜索替换区段测试内容页签设置关闭只读变更 ",
        "ひらがなカタカナ ",
        "，。、；：？！「」『』（）【】《》〈〉…—～　ＡＢＣａｂｃ１２３ ",
        "•·●○■□▲△▼▽◆◇★☆←↑→↓✓×÷±≤≥≠°℃€£¥©®™§─│┌┐└┘├┤┬┴┼",
    );

    #[cfg(feature = "bench")]
    static DONE: std::sync::OnceLock<(Summary, std::time::Duration)> = std::sync::OnceLock::new();

    /// How it went, once it has ended.
    #[cfg(feature = "bench")]
    pub fn done() -> Option<(Summary, std::time::Duration)> {
        DONE.get().copied()
    }

    /// Once in a process, on a thread of its own that nothing waits for.
    pub fn start() {
        static STARTED: AtomicBool = AtomicBool::new(false);
        first(&STARTED, || {
            let _ = crate::background::spawn(|| {
                #[cfg(feature = "bench")]
                let from = std::time::Instant::now();
                let _done = read_through(sample_files().unwrap_or_default(), local_file, LIMIT);
                #[cfg(feature = "bench")]
                let _ = DONE.set((_done, from.elapsed()));
            });
        });
    }

    /// Only an ordinary file on a disk of this computer, shared with everyone meanwhile.
    fn local_file(path: &Path) -> Option<File> {
        if !crate::files::fixed_drive(path) {
            return None;
        }
        fastedit_core::source::open_shared(path).and_then(crate::files::regular).ok()
    }

    /// The files of the fonts the sample is drawn with, fallbacks included: the interface
    /// font's first. A file can be named more than once.
    fn sample_files() -> Result<Vec<PathBuf>> {
        // SAFETY: the shared factory may be asked for and used on any thread.
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let formats = [ui_format(&dw), body_format(&dw, 15.0)];
        Ok(available_paths(formats.into_iter().map(|format| {
            let faces = faces(&dw, &format?, SAMPLE)?;
            Ok::<_, windows::core::Error>(available_paths(faces.iter().map(files_of)))
        })))
    }

    /// The font faces of the runs DirectWrite makes of `text`.
    fn faces(dw: &IDWriteFactory, format: &IDWriteTextFormat, text: &str) -> Result<Vec<IDWriteFontFace>> {
        let text: Vec<u16> = text.encode_utf16().collect();
        let mut faces: Vec<IDWriteFontFace> = vec![];
        let object: *const IDWriteTextRenderer_Vtbl = &RENDERER;
        let this = (&raw const object).cast_mut().cast::<c_void>();
        // SAFETY: `this` points to a pointer to the table, which is what a COM object is.
        // It and `faces` outlive Draw, which calls back on this thread only before it
        // returns, with the context given here.
        unsafe {
            let layout = dw.CreateTextLayout(&text, format, 1.0e6, 100.0)?;
            let renderer = IDWriteTextRenderer::from_raw_borrowed(&this).expect("not null");
            layout.Draw(Some((&raw mut faces).cast_const().cast()), renderer, 0.0, 0.0)?;
        }
        Ok(faces)
    }

    // Warming the font cache is optional. Do not spend more than the
    // entire read budget on pointers for one face.
    fn file_slots(count: u32) -> Result<Vec<Option<IDWriteFontFile>>> {
        let count = count as usize;
        if count > LIMIT as usize / size_of::<Option<IDWriteFontFile>>() {
            return Err(E_INVALIDARG.into());
        }
        let mut files = Vec::new();
        files.try_reserve_exact(count).map_err(|_| E_OUTOFMEMORY)?;
        files.resize_with(count, || None);
        Ok(files)
    }

    // The loader's length excludes the terminator. Use the same buffer
    // limit as other Windows paths, and never pass a wrapped count.
    fn path_capacity(length: u32) -> Result<usize> {
        match length.checked_add(1) {
            Some(n @ 2..=32_768) => Ok(n as usize),
            _ => Err(E_INVALIDARG.into()),
        }
    }

    /// Where the files of a face are, for those that are files.
    fn files_of(face: &IDWriteFontFace) -> Result<Vec<PathBuf>> {
        // SAFETY: the array has the length the first call gave.
        let files = unsafe {
            let mut count = 0;
            face.GetFiles(&mut count, None)?;
            let mut files = file_slots(count)?;
            if files.is_empty() {
                return Ok(vec![]);
            }
            face.GetFiles(&mut count, Some(files.as_mut_ptr()))?;
            if count as usize != files.len() {
                return Err(E_INVALIDARG.into());
            }
            files
        };
        Ok(available_paths(files.iter().flatten().map(|f| file_path(f).map(|path| [path]))))
    }

    fn file_path(file: &IDWriteFontFile) -> Result<PathBuf> {
        // SAFETY: the key belongs to the still-live file. The length was
        // checked before allocation and includes room for the final NUL.
        unsafe {
            let (mut key, mut size) = (std::ptr::null_mut(), 0);
            file.GetReferenceKey(&mut key, &mut size)?;
            if key.is_null() || size == 0 {
                return Err(E_INVALIDARG.into());
            }
            let local = file.GetLoader()?.cast::<IDWriteLocalFontFileLoader>()?;
            let capacity = path_capacity(local.GetFilePathLengthFromKey(key, size)?)?;
            let mut path = vec![0; capacity];
            local.GetFilePathFromKey(key, size, &mut path)?;
            let name = &path[..capacity - 1];
            if name.contains(&0) || path[capacity - 1] != 0 {
                return Err(E_INVALIDARG.into());
            }
            Ok(OsString::from_wide(name).into())
        }
    }

    // A renderer that draws nothing and notes each run's face in the `Vec` that is the
    // drawing context. It holds no state, so it needs no count of its users. Written by
    // hand: the macro for this would need another direct dependency.
    static RENDERER: IDWriteTextRenderer_Vtbl = IDWriteTextRenderer_Vtbl {
        base__: IDWritePixelSnapping_Vtbl {
            base__: IUnknown_Vtbl { QueryInterface: query, AddRef: hold, Release: hold },
            IsPixelSnappingDisabled: snapping_disabled,
            GetCurrentTransform: transform,
            GetPixelsPerDip: pixels_per_dip,
        },
        DrawGlyphRun: glyph_run,
        DrawUnderline: underline,
        DrawStrikethrough: strikethrough,
        DrawInlineObject: inline_object,
    };

    unsafe extern "system" fn query(this: *mut c_void, iid: *const GUID, out: *mut *mut c_void) -> HRESULT {
        if out.is_null() { return E_POINTER }
        // SAFETY: COM supplies writable output and a readable IID when non-null.
        unsafe {
            if iid.is_null() || this.is_null() {
                *out = std::ptr::null_mut();
                return E_POINTER;
            }
            let known = [IUnknown::IID, IDWritePixelSnapping::IID, IDWriteTextRenderer::IID].contains(&*iid);
            *out = if known { this } else { std::ptr::null_mut() };
            if known { S_OK } else { E_NOINTERFACE }
        }
    }
    /// The object lives on the caller's stack for the whole of Draw.
    unsafe extern "system" fn hold(_: *mut c_void) -> u32 {
        1
    }
    unsafe extern "system" fn snapping_disabled(_: *mut c_void, _: *const c_void, out: *mut BOOL) -> HRESULT {
        if out.is_null() { return E_POINTER }
        // SAFETY: a writable result of the type asked for.
        unsafe { *out = false.into() };
        S_OK
    }
    unsafe extern "system" fn transform(_: *mut c_void, _: *const c_void, out: *mut DWRITE_MATRIX) -> HRESULT {
        if out.is_null() { return E_POINTER }
        // SAFETY: a writable result of the type asked for.
        unsafe { *out = DWRITE_MATRIX { m11: 1.0, m22: 1.0, ..Default::default() } };
        S_OK
    }
    unsafe extern "system" fn pixels_per_dip(_: *mut c_void, _: *const c_void, out: *mut f32) -> HRESULT {
        if out.is_null() { return E_POINTER }
        // SAFETY: a writable result of the type asked for.
        unsafe { *out = 1.0 };
        S_OK
    }
    #[allow(clippy::too_many_arguments)]
    unsafe extern "system" fn glyph_run(
        _: *mut c_void,
        context: *const c_void,
        _: f32,
        _: f32,
        _: DWRITE_MEASURING_MODE,
        run: *const DWRITE_GLYPH_RUN,
        _: *const DWRITE_GLYPH_RUN_DESCRIPTION,
        _: *mut c_void,
    ) -> HRESULT {
        if context.is_null() || run.is_null() { return E_POINTER }
        // SAFETY: the context is the `Vec` that `faces` gave to Draw and does not touch
        // meanwhile; the run is valid for this call.
        unsafe {
            let faces = &mut *context.cast_mut().cast::<Vec<IDWriteFontFace>>();
            faces.extend((*run).fontFace.as_ref().cloned());
        }
        S_OK
    }
    // The sample has no underlines, strikethroughs or inline objects.
    unsafe extern "system" fn underline(
        _: *mut c_void,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_UNDERLINE,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }
    unsafe extern "system" fn strikethrough(
        _: *mut c_void,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *const DWRITE_STRIKETHROUGH,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }
    #[allow(clippy::too_many_arguments)]
    unsafe extern "system" fn inline_object(
        _: *mut c_void,
        _: *const c_void,
        _: f32,
        _: f32,
        _: *mut c_void,
        _: BOOL,
        _: BOOL,
        _: *mut c_void,
    ) -> HRESULT {
        S_OK
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn font_buffers_handle_empty_and_unrepresentable_lengths_before_allocation() {
            assert!(file_slots(0).unwrap().is_empty());
            assert_eq!(file_slots(2).unwrap().len(), 2);
            assert!(file_slots(u32::MAX).is_err());
            assert_eq!(path_capacity(1).unwrap(), 2);
            assert_eq!(path_capacity(32_767).unwrap(), 32_768);
            for length in [0, 32_768, u32::MAX] {
                assert!(path_capacity(length).is_err());
            }
        }

        #[test]
        fn renderer_checks_iids_output_pointers_and_glyph_arguments() {
            use std::ptr::{null, null_mut};

            let object: *const IDWriteTextRenderer_Vtbl = &RENDERER;
            let this = (&raw const object).cast_mut().cast();
            let mut out = this;
            let mut faces: Vec<IDWriteFontFace> = vec![];
            let context = (&raw mut faces).cast_const().cast();
            let run = DWRITE_GLYPH_RUN::default();
            // SAFETY: all non-null arguments are live local values of the required types.
            // Missing inputs and outputs are rejected without reading or writing them.
            unsafe {
                assert_eq!(query(this, &IUnknown::IID, null_mut()), E_POINTER);
                assert_eq!(query(this, null(), &mut out), E_POINTER);
                assert!(out.is_null());
                assert_eq!(query(null_mut(), &IUnknown::IID, &mut out), E_POINTER);
                for iid in [IUnknown::IID, IDWritePixelSnapping::IID, IDWriteTextRenderer::IID] {
                    out = null_mut();
                    assert_eq!(query(this, &iid, &mut out), S_OK);
                    assert_eq!(out, this);
                }
                assert_eq!(query(this, &GUID::default(), &mut out), E_NOINTERFACE);
                assert!(out.is_null());
                assert_eq!(snapping_disabled(this, context, null_mut()), E_POINTER);
                assert_eq!(transform(this, context, null_mut()), E_POINTER);
                assert_eq!(pixels_per_dip(this, context, null_mut()), E_POINTER);
                let glyph = |ctx, data| glyph_run(this, ctx, 0.0, 0.0, DWRITE_MEASURING_MODE_NATURAL, data, null(), null_mut());
                assert_eq!(glyph(null(), &run), E_POINTER);
                assert_eq!(glyph(context, null()), E_POINTER);
                assert_eq!(glyph(context, &run), S_OK);
                assert!(faces.is_empty());
            }
        }

        /// The files of the font a family name stands for.
        fn installed(dw: &IDWriteFactory, family: &str) -> Vec<PathBuf> {
            let name: Vec<u16> = family.encode_utf16().chain([0]).collect();
            // SAFETY: the name is terminated and the results are writable for each call.
            unsafe {
                let mut fonts = None;
                dw.GetSystemFontCollection(&mut fonts, false).unwrap();
                let fonts = fonts.unwrap();
                let (mut index, mut found) = (0, BOOL(0));
                fonts.FindFamilyName(windows::core::PCWSTR(name.as_ptr()), &mut index, &mut found).unwrap();
                assert!(found.as_bool(), "Windows 字型驗收需要 {family}，請核對測試環境的字型");
                let font = fonts
                    .GetFontFamily(index)
                    .and_then(|f| f.GetFirstMatchingFont(DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL))
                    .unwrap();
                files_of(&font.CreateFontFace().unwrap()).unwrap()
            }
        }

        #[test]
        fn the_sample_names_the_files_of_the_fonts_that_draw_it() {
            let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.unwrap();
            let paths = sample_files().unwrap();
            assert!(!paths.is_empty() && paths.iter().all(|p| p.is_file()), "{paths:?}");
            let known = |p: &PathBuf| paths.iter().any(|q| q.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy()));
            for family in ["Microsoft JhengHei UI", "Consolas"] {
                assert!(installed(&dw, family).iter().all(known), "{family}: {paths:?}");
            }
            // Whatever stands in for Consolas has the Chinese characters, and is listed.
            for format in [ui_format(&dw).unwrap(), body_format(&dw, 15.0).unwrap()] {
                let used = faces(&dw, &format, "中简").unwrap();
                assert!(!used.is_empty());
                let mut glyphs = 0;
                for face in used {
                    for c in ['中', '简'] {
                        let (code, mut glyph) = (c as u32, 0u16);
                        // SAFETY: one code point and room for its one glyph.
                        unsafe { face.GetGlyphIndices(&code, 1, &mut glyph) }.unwrap();
                        glyphs += u32::from(glyph != 0);
                    }
                    assert!(files_of(&face).unwrap().iter().all(known));
                }
                assert!(glyphs >= 2);
            }
            let read = read_through(paths, local_file, LIMIT);
            assert!(read.files > 0 && read.bytes > 0 && read.bytes <= LIMIT);
        }

        #[test]
        fn only_files_on_this_computer_are_opened() {
            assert!(local_file(&std::env::current_exe().unwrap()).is_some());
            for path in [r"\\server\share\font.ttf", r"\\.\NUL", "no-such-font.ttf"] {
                assert!(local_file(Path::new(path)).is_none(), "{path}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Files of these sizes in a folder of their own, removed on drop.
    struct Fonts(PathBuf, Vec<PathBuf>);
    #[test]
    fn a_second_fixture_never_reuses_or_cleans_the_first_directory() {
        let first = Fonts::new("collision", &[5]);
        let marker = first.0.join("keep");
        std::fs::write(&marker, b"unrelated").unwrap();
        {
            let other = Fonts::new("collision", &[1]);
            assert_ne!(first.0, other.0);
            assert_eq!(std::fs::read(&other.1[0]).unwrap(), [7]);
        }
        assert_eq!(std::fs::read(&first.1[0]).unwrap(), [7; 5]);
        assert_eq!(std::fs::read(&marker).unwrap(), b"unrelated");
        std::fs::remove_file(marker).unwrap();
    }

    impl Fonts {
        fn new(name: &str, sizes: &[usize]) -> Self {
            let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(2).unwrap().join(".work");
            std::fs::create_dir_all(&root).unwrap();
            let folder = (0..).find_map(|n| {
                let path = root.join(format!("fonts-{}-{name}-{n}", std::process::id()));
                match std::fs::create_dir(&path) {
                    Ok(()) => Some(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => None,
                    Err(e) => panic!("creating font fixture: {e}"),
                }
            }).unwrap();
            let paths = sizes
                .iter()
                .enumerate()
                .map(|(i, &n)| {
                    let path = folder.join(format!("{i}.ttf"));
                    std::fs::write(&path, vec![7; n]).unwrap();
                    path
                })
                .collect();
            Fonts(folder, paths)
        }
    }
    impl Drop for Fonts {
        fn drop(&mut self) {
            for path in &self.1 {
                let _ = std::fs::remove_file(path);
            }
            let _ = std::fs::remove_dir(&self.0);
        }
    }

    fn open(path: &Path) -> Option<File> {
        File::open(path).ok()
    }

    #[test]
    fn an_unavailable_format_face_or_file_does_not_discard_other_paths() {
        let one = |name| Ok::<_, &str>([PathBuf::from(name)]);
        let interface = available_paths([one("ui"), Err("key"), one("fallback")]);
        let families = [Ok(interface), Err("format"), Ok(available_paths([Err("face"), one("text")]))];
        assert_eq!(available_paths(families), ["ui", "fallback", "text"].map(PathBuf::from));
        assert!(available_paths([Err::<Vec<PathBuf>, _>("none")]).is_empty());
    }

    #[test]
    fn each_file_is_read_whole_and_once() {
        // More than one buffer, and an empty one.
        let fonts = Fonts::new("once", &[(1 << 20) * 2 + 5, 10, 0]);
        let upper = PathBuf::from(fonts.1[0].to_string_lossy().to_uppercase());
        let paths = fonts.1.iter().cloned().chain(fonts.1.iter().cloned()).chain([upper]);
        let done = read_through(paths, open, LIMIT);
        assert_eq!((done.files, done.bytes), (3, (2 << 20) + 15));
    }

    #[test]
    fn the_total_stays_within_the_limit() {
        let fonts = Fonts::new("limit", &[60, 50, 40, 1]);
        // The second does not fit; smaller ones after it still do.
        let done = read_through(fonts.1.clone(), open, 100);
        assert_eq!((done.files, done.bytes), (2, 100));
        let done = read_through(fonts.1.clone(), open, 0);
        assert_eq!((done.files, done.bytes), (0, 0));
    }

    #[test]
    fn what_cannot_be_read_is_passed_over() {
        let fonts = Fonts::new("unread", &[10, 20]);
        // Missing, a folder, and one the opener refuses.
        let paths = [fonts.0.join("missing.ttf"), fonts.0.clone(), fonts.1[0].clone(), fonts.1[1].clone()];
        let refused = fonts.1[0].clone();
        let done = read_through(paths, |p| (p != refused).then(|| open(p)).flatten(), LIMIT);
        assert_eq!((done.files, done.bytes), (1, 20));
    }

    #[test]
    fn started_only_once() {
        let (started, mut runs) = (AtomicBool::new(false), 0);
        for _ in 0..3 {
            first(&started, || runs += 1);
        }
        assert_eq!(runs, 1);
    }
}
