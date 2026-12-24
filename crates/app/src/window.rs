//! The Win32 window: messages, menus, dialogs, input method and clipboard.
use crate::app::{deliver, App, Ask};
use crate::card::Card;
use crate::edit::{Cmd, Move};
use crate::files::{wide, Stamp};
use crate::tab::{After, State, Version};
use crate::text::plain;
use fastedit_core::{EditKind, Enc};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Controls::Dialogs::*;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::Ime::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

type Job = Box<dyn FnOnce(&mut App) + Send>;
static JOBS: Mutex<VecDeque<Job>> = Mutex::new(VecDeque::new());
static MAIN: AtomicIsize = AtomicIsize::new(0);
/// The tab, its token, and the file as it was.
type Watched = Option<(u64, u64, PathBuf, Stamp)>;
static WATCHED: Mutex<Watched> = Mutex::new(None);

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    static FIND: Cell<HWND> = const { Cell::new(HWND(std::ptr::null_mut())) };
    static HIGH: Cell<u16> = const { Cell::new(0) };
    static DEPTH: Cell<u32> = const { Cell::new(0) };
    /// The latest keyboard, mouse or wheel message.
    static INPUT: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Whether the timer that waits for the graphics card runs.
    static CARD_WAIT: Cell<bool> = const { Cell::new(false) };
}
const CARD_TIMER: usize = 2;

fn note_input(m: u32) {
    if matches!(m, WM_KEYFIRST..=WM_KEYLAST | WM_MOUSEFIRST..=WM_MOUSELAST | WM_VSCROLL | WM_IME_COMPOSITION) {
        INPUT.set(Some(Instant::now()));
    }
}

/// Moves to the graphics card when it is ready and the person pauses.
fn card(h: HWND) {
    let quiet = INPUT.get().map_or(Duration::MAX, |t| t.elapsed());
    // Something holds the mouse: text being selected, or the scroll bar being dragged.
    let dragging = !unsafe { GetCapture() }.is_invalid();
    let Some((moved, waiting)) = with(|a| a.card_tick(quiet, dragging)) else { return };
    if CARD_WAIT.replace(waiting) != waiting {
        if waiting {
            unsafe { SetTimer(Some(h), CARD_TIMER, 100, None) };
        } else {
            let _ = unsafe { KillTimer(Some(h), CARD_TIMER) };
        }
    }
    if moved {
        #[cfg(feature = "bench")]
        let from = Instant::now();
        invalidate(h);
        let _ = unsafe { UpdateWindow(h) };
        #[cfg(feature = "bench")]
        with(|a| a.gfx.card.log.frame_ms = from.elapsed().as_secs_f64() * 1e3);
    }
}

/// Runs `f` on the UI thread, then repaints.
pub fn post(f: impl FnOnce(&mut App) + Send + 'static) {
    JOBS.lock().unwrap().push_back(Box::new(f));
    let _ = unsafe { PostMessageW(Some(HWND(MAIN.load(Ordering::Relaxed) as _)), WM_APP, WPARAM(0), LPARAM(0)) };
}
pub fn watch(w: Watched) {
    *WATCHED.lock().unwrap() = w;
}

/// `None` while the app is busy, which only happens for messages Windows sends us
/// in the middle of our own calls.
pub fn with<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}
/// A job must never be lost: while the app is busy, it waits for the next message.
fn jobs() {
    while with(|_| ()).is_some() {
        let job = JOBS.lock().unwrap().pop_front();
        let Some(job) = job else { break };
        with(job);
    }
}
fn invalidate(h: HWND) {
    let _ = unsafe { InvalidateRect(Some(h), None, false) };
}
fn act(h: HWND, f: impl FnOnce(&mut App)) {
    with(f);
    invalidate(h);
    modals(h);
}

pub fn message(h: HWND, text: &str, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let t = wide(text);
    unsafe { MessageBoxW(Some(h), PCWSTR(t.as_ptr()), w!("FastEdit"), style) }
}

fn modals(h: HWND) {
    thread_local!(static BUSY: Cell<bool> = const { Cell::new(false) });
    if BUSY.get() {
        return;
    }
    BUSY.set(true);
    while let Some(m) = with(|a| a.modals.pop_front()).flatten() {
        let tab = m.tab;
        // A tab that is gone has nothing left to ask about; an error is still worth reading.
        let name = with(|a| a.at(tab).map(|i| a.tabs[i].full_name())).flatten();
        if name.is_none() && !matches!(m.ask, Ask::Error(_)) {
            continue;
        }
        match m.ask {
            Ask::Error(t) => {
                message(h, &t, MB_ICONERROR);
            }
            Ask::Copy => {
                let t = "這個檔案超過 256 MB，目前是唯讀檢視。\n\n要編輯的話，會先在這台電腦建立一份副本，原檔在您存檔前不會變動。要建立副本嗎？";
                if message(h, t, MB_YESNO | MB_ICONQUESTION) == IDYES {
                    with(|a| a.make_copy(tab));
                }
            }
            Ask::Dirty(after) => match message(h, &format!("{}\n\n內容還沒有存檔，要先存檔嗎？", name.unwrap_or_default()), MB_YESNOCANCEL | MB_ICONWARNING) {
                IDYES => {
                    with(|a| a.save_then(tab, after));
                }
                IDNO => {
                    with(|a| a.discard_then(tab, after));
                }
                _ => {
                    with(|a| a.stay(tab));
                }
            },
            Ask::SaveChanged(path) => {
                let t = format!("{}\n\n這個檔案開啟之後，已被其他程式修改或移除。\n\n仍要用目前的內容覆蓋嗎？選「否」可以改用另存新檔。", plain(&path.to_string_lossy()));
                if message(h, &t, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                    with(|a| a.save(tab, Some(path), true, false));
                } else {
                    with(|a| a.stay(tab));
                }
            }
            Ask::SaveInPlace { path, force, why } => {
                let t = format!("{}\n\n無法用安全的方式存檔：{why}。\n\n要直接覆寫這個檔案嗎？覆寫中途若斷線，原檔可能不完整，但完整內容會保留在這台電腦。", plain(&path.to_string_lossy()));
                if message(h, &t, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
                    with(|a| a.save(tab, Some(path), force, true));
                } else {
                    with(|a| a.stay(tab));
                }
            }
            Ask::SaveAs => match pick_file(h, true) {
                Some(p) => {
                    with(|a| a.save(tab, Some(p), false, false));
                }
                None => {
                    with(|a| a.stay(tab));
                }
            },
        }
        invalidate(h);
    }
    BUSY.set(false);
    if with(|a| a.quit) == Some(true) {
        let _ = unsafe { DestroyWindow(h) };
    }
}

pub fn pick_file(h: HWND, save: bool) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let filter: Vec<u16> = "所有檔案\0*.*\0文字檔\0*.txt;*.log;*.sql;*.csv;*.json;*.xml\0\0".encode_utf16().collect();
    let mut o = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: h,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buf.as_mut_ptr()),
        nMaxFile: buf.len() as u32,
        Flags: OFN_EXPLORER | OFN_NOCHANGEDIR | if save { OFN_OVERWRITEPROMPT } else { OFN_FILEMUSTEXIST },
        ..Default::default()
    };
    let ok = unsafe { if save { GetSaveFileNameW(&mut o) } else { GetOpenFileNameW(&mut o) } };
    let n = buf.iter().position(|&c| c == 0)?;
    ok.as_bool().then(|| PathBuf::from(String::from_utf16_lossy(&buf[..n])))
}

#[cfg(feature = "bench")]
pub fn pick_folder(h: HWND) -> Option<PathBuf> {
    use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let b = BROWSEINFOW {
            hwndOwner: h,
            lpszTitle: w!("選擇要量測的位置"),
            ulFlags: BIF_NEWDIALOGSTYLE | BIF_RETURNONLYFSDIRS,
            ..Default::default()
        };
        let id = SHBrowseForFolderW(&b);
        if id.is_null() {
            return None;
        }
        let mut p = [0u16; 32768];
        let ok = SHGetPathFromIDListEx(id, &mut p, GPFIDL_DEFAULT).as_bool();
        CoTaskMemFree(Some(id as _));
        let n = p.iter().position(|&c| c == 0)?;
        ok.then(|| PathBuf::from(String::from_utf16_lossy(&p[..n])))
    }
}

pub fn set_clipboard(h: HWND, text: &[u16]) -> bool {
    unsafe {
        let Ok(m) = GlobalAlloc(GMEM_MOVEABLE, (text.len() + 1) * 2) else { return false };
        let p = GlobalLock(m) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(m));
            return false;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), p, text.len());
        *p.add(text.len()) = 0;
        let _ = GlobalUnlock(m);
        let mut ok = false;
        if OpenClipboard(Some(h)).is_ok() {
            // Windows owns the memory once it has taken it.
            ok = EmptyClipboard().is_ok() && SetClipboardData(13, Some(HANDLE(m.0))).is_ok();
            let _ = CloseClipboard();
        }
        if !ok {
            let _ = GlobalFree(Some(m));
        }
        ok
    }
}
const PASTE_MAX: usize = 200 * 1024 * 1024;
fn clipboard(h: HWND) -> Option<String> {
    unsafe {
        OpenClipboard(Some(h)).ok()?;
        let s = GetClipboardData(13).ok().and_then(|d| {
            let m = HGLOBAL(d.0);
            if GlobalSize(m) > PASTE_MAX {
                with(|a| a.tab_mut().buf.message = "剪貼簿內容超過 200 MB，無法貼上".into());
                return None;
            }
            let p = GlobalLock(m) as *const u16;
            if p.is_null() {
                return None;
            }
            let all = std::slice::from_raw_parts(p, GlobalSize(m) / 2);
            let n = all.iter().position(|&c| c == 0).unwrap_or(all.len());
            let s = String::from_utf16_lossy(&all[..n]);
            let _ = GlobalUnlock(m);
            Some(s)
        });
        let _ = CloseClipboard();
        s
    }
}

const NEW: usize = 1;
const OPEN: usize = 2;
const RELOAD: usize = 3;
const SAVE: usize = 4;
const SAVE_AS: usize = 5;
const QUIT: usize = 6;
const UNDO: usize = 10;
const REDO: usize = 11;
const CUT: usize = 12;
const COPY: usize = 13;
const PASTE: usize = 14;
const ALL: usize = 15;
const FIND_BAR: usize = 20;
const NEXT: usize = 21;
const PREV: usize = 22;
const GOTO: usize = 23;
const BIGGER: usize = 30;
const SMALLER: usize = 31;
#[cfg(feature = "bench")]
const BENCH: usize = 40;
const ABOUT: usize = 41;
const ENC0: usize = 50;

fn menus() -> windows::core::Result<HMENU> {
    let enc: Vec<(usize, &str)> = Enc::ALL.iter().enumerate().map(|(i, e)| (ENC0 + i, e.name())).collect();
    let groups: [(&str, &[(usize, &str)]); 6] = [
        ("檔案(&F)", &[(NEW, "開新檔案\tCtrl+N"), (OPEN, "開啟…\tCtrl+O"), (RELOAD, "重新載入\tF5"), (0, ""), (SAVE, "儲存\tCtrl+S"), (SAVE_AS, "另存新檔…\tCtrl+Alt+S"), (0, ""), (QUIT, "結束\tAlt+F4")]),
        ("編輯(&E)", &[(UNDO, "復原\tCtrl+Z"), (REDO, "重做\tCtrl+Y"), (0, ""), (CUT, "剪下\tCtrl+X"), (COPY, "複製\tCtrl+C"), (PASTE, "貼上\tCtrl+V"), (0, ""), (ALL, "全選\tCtrl+A")]),
        ("搜尋(&S)", &[(FIND_BAR, "尋找…\tCtrl+F"), (NEXT, "下一筆\tF3"), (PREV, "上一筆\tShift+F3"), (0, ""), (GOTO, "跳到行號…\tCtrl+G")]),
        ("檢視(&V)", &[(BIGGER, "放大\tCtrl+滾輪"), (SMALLER, "縮小")]),
        ("編碼(&N)", &enc),
        #[cfg(feature = "bench")]
        ("量測(&T)", &[(BENCH, "執行速度量測…"), (0, ""), (ABOUT, "關於試作版")]),
        #[cfg(not(feature = "bench"))]
        ("說明(&H)", &[(ABOUT, "關於試作版")]),
    ];
    unsafe {
        let bar = CreateMenu()?;
        for (title, items) in groups {
            let m = CreatePopupMenu()?;
            for (id, text) in items {
                let t = wide(text);
                AppendMenuW(m, if *id == 0 { MF_SEPARATOR } else { MF_STRING }, *id, PCWSTR(t.as_ptr()))?;
            }
            let t = wide(title);
            AppendMenuW(bar, MF_POPUP, m.0 as usize, PCWSTR(t.as_ptr()))?;
        }
        Ok(bar)
    }
}

fn find_text() -> String {
    let mut b = [0u16; 1024];
    let n = unsafe { GetWindowTextW(FIND.get(), &mut b) };
    String::from_utf16_lossy(&b[..n as usize])
}
fn show_find(h: HWND, goto: Option<bool>) {
    act(h, |a| a.find_open = goto);
    unsafe {
        let e = FIND.get();
        if goto.is_some() {
            place_find(h);
            let _ = SetWindowTextW(e, w!(""));
            let _ = ShowWindow(e, SW_SHOW);
            let _ = SetFocus(Some(e));
        } else {
            let _ = ShowWindow(e, SW_HIDE);
            let _ = SetFocus(Some(h));
        }
    }
}
fn place_find(h: HWND) {
    let s = |v: i32| v * unsafe { GetDpiForWindow(h) } as i32 / 96;
    let _ = unsafe { MoveWindow(FIND.get(), s(8), s(7), s(310), s(24), true) };
}
fn find(h: HWND, back: bool) {
    let t = find_text();
    match with(|a| a.find_open).flatten() {
        Some(true) => {
            if let Ok(n) = t.trim().replace(',', "").parse() {
                act(h, |a| a.push(Cmd::GotoLine(n)));
            }
            show_find(h, None);
        }
        Some(false) => act(h, |a| a.find(t, back)),
        None if t.is_empty() => show_find(h, Some(false)),
        None => act(h, |a| {
            a.find_open = Some(false);
            a.find(t, back)
        }),
    }
}

fn command(h: HWND, id: usize) {
    match id {
        NEW => act(h, |a| a.leave(a.id(), After::New)),
        OPEN => {
            // The dialog is for the tab that was on screen when it was asked for.
            let tab = with(|a| a.id());
            if let (Some(tab), Some(p)) = (tab, pick_file(h, false)) {
                act(h, |a| a.leave(tab, After::Open(p)));
            }
        }
        RELOAD => act(h, |a| {
            if let Some(p) = a.tab().buf.path.clone() {
                a.leave(a.id(), After::Open(p))
            }
        }),
        SAVE => act(h, |a| a.save(a.id(), None, false, false)),
        SAVE_AS => act(h, |a| a.ask(a.id(), Ask::SaveAs)),
        QUIT => act(h, |a| a.leave(a.id(), After::Quit)),
        UNDO => act(h, |a| a.push(Cmd::Undo)),
        REDO => act(h, |a| a.push(Cmd::Redo)),
        CUT => act(h, |a| a.push(Cmd::Copy { cut: true })),
        COPY => act(h, |a| a.push(Cmd::Copy { cut: false })),
        PASTE => {
            if let Some(t) = clipboard(h) {
                act(h, |a| a.push(Cmd::Insert(t, EditKind::Single)));
            }
        }
        ALL => act(h, |a| a.push(Cmd::SelectAll)),
        FIND_BAR => show_find(h, Some(false)),
        NEXT => find(h, false),
        PREV => find(h, true),
        GOTO => show_find(h, Some(true)),
        BIGGER => zoom(h, 1.0),
        SMALLER => zoom(h, -1.0),
        #[cfg(feature = "bench")]
        BENCH => crate::bench::ask(h),
        ABOUT => {
            let t = format!(
                "FastEdit 試作版 {}\n\n用來驗證速度與中文輸入，請先不要拿來編輯重要檔案。\n\n不連網、不自動更新、不收集資料。",
                env!("CARGO_PKG_VERSION")
            );
            message(h, &t, MB_ICONINFORMATION);
        }
        id if (ENC0..ENC0 + Enc::ALL.len()).contains(&id) => act(h, |a| {
            let tab = a.tab_mut();
            if tab.buf.state != State::Loading {
                tab.set_encoding(Enc::ALL[id - ENC0])
            }
        }),
        _ => {}
    }
}
fn zoom(h: HWND, d: f32) {
    act(h, |a| a.zoom(d));
}

fn key(h: HWND, vk: VIRTUAL_KEY) -> bool {
    let down = |k: VIRTUAL_KEY| unsafe { GetKeyState(k.0 as i32) } < 0;
    let (ctrl, shift, alt) = (down(VK_CONTROL), down(VK_SHIFT), down(VK_MENU));
    let m = match (vk, ctrl) {
        (VK_LEFT, false) => Some(Move::Left),
        (VK_LEFT, true) => Some(Move::WordLeft),
        (VK_RIGHT, false) => Some(Move::Right),
        (VK_RIGHT, true) => Some(Move::WordRight),
        (VK_UP, false) => Some(Move::Up),
        (VK_DOWN, false) => Some(Move::Down),
        (VK_PRIOR, _) => Some(Move::PageUp),
        (VK_NEXT, _) => Some(Move::PageDown),
        (VK_HOME, false) => Some(Move::Home),
        (VK_END, false) => Some(Move::End),
        (VK_HOME, true) => Some(Move::DocHome),
        (VK_END, true) => Some(Move::DocEnd),
        _ => None,
    };
    if let Some(m) = m {
        act(h, |a| a.push(Cmd::Move(m, shift)));
        return true;
    }
    let id = match (vk, ctrl, alt) {
        (VK_UP, true, _) => {
            act(h, |a| a.push(Cmd::Scroll(-1)));
            return true;
        }
        (VK_DOWN, true, _) => {
            act(h, |a| a.push(Cmd::Scroll(1)));
            return true;
        }
        (VK_DELETE, false, _) if !shift => {
            act(h, |a| a.push(Cmd::Delete));
            return true;
        }
        (VK_DELETE, false, _) => CUT,
        (VK_INSERT, true, _) => COPY,
        (VK_INSERT, false, _) if shift => PASTE,
        (VK_F3, _, _) => if shift { PREV } else { NEXT },
        (VK_F5, _, _) => RELOAD,
        (VK_S, true, true) => SAVE_AS,
        (_, true, true) => return false, // AltGr types characters.
        (VK_N, true, _) => NEW,
        (VK_O, true, _) => OPEN,
        (VK_S, true, _) => SAVE,
        (VK_Z, true, _) => if shift { REDO } else { UNDO },
        (VK_Y, true, _) => REDO,
        (VK_X, true, _) => CUT,
        (VK_C, true, _) => COPY,
        (VK_V, true, _) => PASTE,
        (VK_A, true, _) => ALL,
        (VK_F, true, _) => FIND_BAR,
        (VK_G, true, _) => GOTO,
        (VK_OEM_PLUS | VK_ADD, true, _) => BIGGER,
        (VK_OEM_MINUS | VK_SUBTRACT, true, _) => SMALLER,
        _ => return false,
    };
    command(h, id);
    true
}

// ---- Input method ----------------------------------------------------------------------

fn ime_string(c: HIMC, what: IME_COMPOSITION_STRING) -> Vec<u16> {
    unsafe {
        let n = ImmGetCompositionStringW(c, what, None, 0).max(0) as usize;
        let mut v = vec![0u16; n / 2];
        ImmGetCompositionStringW(c, what, Some(v.as_mut_ptr() as _), (v.len() * 2) as u32);
        v
    }
}
/// Puts the candidate window at the caret, below the line.
fn ime_place(h: HWND, (x, y, lh): (i32, i32, i32)) {
    unsafe {
        // Some input methods ask the system caret instead.
        let _ = SetCaretPos(x, y);
        let c = ImmGetContext(h);
        if c.is_invalid() {
            return;
        }
        let p = POINT { x, y };
        let _ = ImmSetCompositionWindow(c, &COMPOSITIONFORM { dwStyle: CFS_POINT, ptCurrentPos: p, rcArea: RECT::default() });
        let area = RECT { left: x, top: y, right: x + 2, bottom: y + lh };
        let f = CANDIDATEFORM { dwIndex: 0, dwStyle: CFS_EXCLUDE, ptCurrentPos: POINT { x, y: y + lh }, rcArea: area };
        let _ = ImmSetCandidateWindow(c, &f);
        let _ = ImmReleaseContext(h, c);
    }
}
fn composition(h: HWND, flags: u32) {
    unsafe {
        let c = ImmGetContext(h);
        if c.is_invalid() {
            return;
        }
        if flags & GCS_RESULTSTR.0 != 0 {
            let t = String::from_utf16_lossy(&ime_string(c, GCS_RESULTSTR));
            act(h, |a| {
                a.tab_mut().view.comp = None;
                a.stats.key_at.get_or_insert_with(Instant::now);
                if !t.is_empty() {
                    a.push(Cmd::Insert(t, EditKind::Single));
                }
            });
        }
        if flags & GCS_COMPSTR.0 != 0 {
            let t = ime_string(c, GCS_COMPSTR);
            let cur = ImmGetCompositionStringW(c, GCS_CURSORPOS, None, 0).max(0) as usize & 0xFFFF;
            act(h, |a| {
                let cur = cur.min(t.len());
                a.tab_mut().view.comp = (!t.is_empty()).then_some((t, cur));
            });
        } else if flags == 0 {
            act(h, |a| a.tab_mut().view.comp = None);
        }
        let _ = ImmReleaseContext(h, c);
    }
}
/// A click elsewhere finishes what is being composed.
fn finish_composition(h: HWND) {
    if with(|a| a.tab().view.comp.is_some()) == Some(true) {
        unsafe {
            let c = ImmGetContext(h);
            let _ = ImmNotifyIME(c, NI_COMPOSITIONSTR, CPS_COMPLETE, 0);
            let _ = ImmReleaseContext(h, c);
        }
    }
}

// ---- Messages --------------------------------------------------------------------------

fn paint(h: HWND) {
    let mut ps = PAINTSTRUCT::default();
    unsafe { BeginPaint(h, &mut ps) };
    let r = with(|a| (a.paint(), a.tab().title(), a.tab().view.scroll));
    let _ = unsafe { EndPaint(h, &ps) };
    let Some((caret, title, (pos, page, range))) = r else { return };
    thread_local! {
        static TITLE: RefCell<String> = const { RefCell::new(String::new()) };
        static BAR: Cell<(i32, u32)> = const { Cell::new((-1, 0)) };
    }
    if TITLE.with(|t| *t.borrow() != title) {
        let t = wide(&title);
        let _ = unsafe { SetWindowTextW(h, PCWSTR(t.as_ptr())) };
        TITLE.with(|t| *t.borrow_mut() = title);
    }
    let scale = |v: u64| (v as u128 * SCROLL as u128 / range as u128) as i32;
    let bar = (scale(pos), scale(page).max(1) as u32);
    if BAR.replace(bar) != bar {
        let s = SCROLLINFO {
            cbSize: size_of::<SCROLLINFO>() as u32,
            fMask: SIF_ALL | SIF_DISABLENOSCROLL,
            nMin: 0,
            nMax: SCROLL,
            nPage: bar.1,
            nPos: bar.0,
            nTrackPos: 0,
        };
        unsafe { windows::Win32::UI::Controls::SetScrollInfo(h, SB_VERT, &s, true) };
    }
    if let Some(c) = caret {
        ime_place(h, c);
    }
    card(h);
    modals(h);
}
const SCROLL: i32 = 1_000_000;

fn point(l: LPARAM) -> (i32, i32) {
    (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
}

fn handle(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> Option<isize> {
    let shift = || unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
    match m {
        WM_APP => {
            jobs();
            with(|a| a.pump());
            invalidate(h);
            modals(h);
        }
        WM_PAINT => paint(h),
        WM_ERASEBKGND => return Some(1),
        // Lets a measurement make the window larger than the build machine's screen.
        #[cfg(feature = "bench")]
        WM_GETMINMAXINFO => {
            let info = unsafe { &mut *(l.0 as *mut MINMAXINFO) };
            info.ptMaxTrackSize = POINT { x: 8192, y: 8192 };
        }
        WM_SIZE => {
            let (x, y) = ((l.0 & 0xFFFF) as u32, (l.0 >> 16 & 0xFFFF) as u32);
            with(|a| {
                a.size = (x, y);
                a.gfx.resize(x, y);
            })?;
            invalidate(h);
        }
        WM_DPICHANGED => {
            with(|a| a.dpi = (w.0 & 0xFFFF).clamp(48, 960) as f32);
            let r = unsafe { *(l.0 as *const RECT) };
            let f = SWP_NOZORDER | SWP_NOACTIVATE;
            let _ = unsafe { SetWindowPos(h, None, r.left, r.top, r.right - r.left, r.bottom - r.top, f) };
            place_find(h);
            invalidate(h);
        }
        WM_TIMER if w.0 == CARD_TIMER => card(h),
        WM_TIMER => {
            jobs();
            with(|a| {
                a.blink = !a.blink || !a.focused;
                a.pump()
            });
            invalidate(h);
        }
        WM_SETFOCUS | WM_KILLFOCUS => {
            let on = m == WM_SETFOCUS;
            unsafe {
                if on {
                    // Never shown; it tells input methods where typing happens.
                    let _ = CreateCaret(h, None, 1, 20);
                } else {
                    let _ = DestroyCaret();
                }
            }
            with(|a| a.focused = on);
            invalidate(h);
        }
        WM_COMMAND if l.0 == 0 => command(h, w.0 & 0xFFFF),
        WM_COMMAND => return None,
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            if !key(h, VIRTUAL_KEY(w.0 as u16)) {
                return None;
            }
        }
        WM_CHAR => {
            let c = w.0 as u16;
            with(|a| {
                a.stats.key_at.get_or_insert_with(Instant::now);
            });
            match c {
                8 => act(h, |a| a.push(Cmd::Backspace)),
                13 => act(h, |a| a.push(Cmd::Insert("\n".into(), EditKind::Single))),
                9 | 32.. if c != 127 => {
                    let high = HIGH.replace(if (0xD800..0xDC00).contains(&c) { c } else { 0 });
                    let units = if (0xDC00..0xE000).contains(&c) { vec![high, c] } else { vec![c] };
                    if let Ok(s) = String::from_utf16(&units) {
                        act(h, |a| a.push(Cmd::Insert(s, EditKind::Typing)));
                    }
                }
                _ => {
                    with(|a| a.stats.key_at = None);
                }
            }
        }
        WM_MOUSEWHEEL => {
            let d = (w.0 >> 16) as i16;
            if w.0 & 8 != 0 {
                zoom(h, d.signum() as f32);
            } else {
                thread_local!(static REST: Cell<i32> = const { Cell::new(0) });
                // Fine-grained wheels and touchpads send parts of a step.
                let total = REST.get() + d as i32 * 3;
                REST.set(total % 120);
                act(h, |a| a.push(Cmd::Scroll(-(total / 120) as i64)));
            }
        }
        WM_MOUSEHWHEEL => act(h, |a| a.tab_mut().view.pan((w.0 >> 16) as i16 as f32 / 2.0)),
        WM_VSCROLL => {
            let c = match SCROLLBAR_COMMAND((w.0 & 0xFFFF) as i32) {
                SB_LINEUP => Some(Cmd::Scroll(-1)),
                SB_LINEDOWN => Some(Cmd::Scroll(1)),
                SB_PAGEUP => Some(Cmd::Scroll(-30)),
                SB_PAGEDOWN => Some(Cmd::Scroll(30)),
                SB_THUMBTRACK | SB_THUMBPOSITION => {
                    let mut s = SCROLLINFO { cbSize: size_of::<SCROLLINFO>() as u32, fMask: SIF_TRACKPOS, ..Default::default() };
                    let _ = unsafe { GetScrollInfo(h, SB_VERT, &mut s) };
                    Some(Cmd::ScrollTo(s.nTrackPos as f64 / SCROLL as f64))
                }
                _ => None,
            };
            if let Some(c) = c {
                act(h, |a| a.push(c));
            }
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            finish_composition(h);
            let (x, y) = point(l);
            unsafe {
                let _ = SetFocus(Some(h));
                SetCapture(h);
            }
            act(h, |a| {
                if let Some((row, x)) = a.here().hit(x, y) {
                    a.push(if m == WM_LBUTTONDOWN { Cmd::Click { row, x, extend: shift() } } else { Cmd::Word { row, x } });
                }
            });
        }
        WM_MOUSEMOVE if w.0 & 1 != 0 && unsafe { GetCapture() } == h => {
            let (x, y) = point(l);
            act(h, |a| {
                let d = a.here().beyond(y);
                if d != 0 {
                    a.push(Cmd::Scroll(d));
                }
                if let Some((row, x)) = a.here().hit(x, y) {
                    a.push(Cmd::Click { row, x, extend: true });
                }
            });
        }
        WM_LBUTTONUP => {
            let _ = unsafe { ReleaseCapture() };
        }
        WM_SETCURSOR if (l.0 & 0xFFFF) as u32 == HTCLIENT && w.0 == h.0 as usize => {
            unsafe { SetCursor(LoadCursorW(None, IDC_IBEAM).ok()) };
            return Some(1);
        }
        WM_IME_SETCONTEXT => {
            // We draw the composition ourselves; keep only the candidate window.
            let l = LPARAM(l.0 & !(ISC_SHOWUICOMPOSITIONWINDOW as i32 as isize & 0xFFFF_FFFF));
            return Some(unsafe { DefWindowProcW(h, m, w, l) }.0);
        }
        WM_IME_STARTCOMPOSITION => {}
        WM_IME_COMPOSITION => composition(h, l.0 as u32),
        WM_IME_ENDCOMPOSITION => act(h, |a| a.tab_mut().view.comp = None),
        WM_DROPFILES => {
            let d = HDROP(w.0 as _);
            let mut b = vec![0u16; 32768];
            let n = unsafe { DragQueryFileW(d, 0, Some(&mut b)) } as usize;
            unsafe { DragFinish(d) };
            act(h, |a| a.leave(a.id(), After::Open(PathBuf::from(String::from_utf16_lossy(&b[..n])))));
        }
        WM_CLOSE => act(h, |a| a.leave(a.id(), After::Quit)),
        WM_QUERYENDSESSION => {
            // Signing out must not throw away changes or stop in the middle of a save.
            let unsaved = with(|a| a.unsaved()) != Some(false);
            if unsaved {
                let _ = unsafe { ShutdownBlockReasonCreate(h, w!("還有內容沒有存檔")) };
            }
            return Some(!unsaved as isize);
        }
        WM_ENDSESSION => {
            let _ = unsafe { ShutdownBlockReasonDestroy(h) };
        }
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        _ => return None,
    }
    Some(0)
}

/// Notes where the time of one message goes, so that a measured stall can be explained.
#[cfg(feature = "bench")]
pub mod trace {
    use std::cell::RefCell;
    use std::time::Instant;
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentThread, GetThreadTimes};
    thread_local! {
        static STEPS: RefCell<Vec<(&'static str, Instant)>> = const { RefCell::new(vec![]) };
    }
    pub fn mark(name: &'static str) {
        STEPS.with(|s| s.borrow_mut().push((name, Instant::now())));
    }
    pub fn start() -> (f64, u32) {
        STEPS.with(|s| s.borrow_mut().clear());
        now()
    }
    fn now() -> (f64, u32) {
        let [mut a, mut b, mut k, mut u] = [FILETIME::default(); 4];
        let mut m = PROCESS_MEMORY_COUNTERS::default();
        unsafe {
            let _ = GetThreadTimes(GetCurrentThread(), &mut a, &mut b, &mut k, &mut u);
            let _ = K32GetProcessMemoryInfo(GetCurrentProcess(), &mut m, size_of::<PROCESS_MEMORY_COUNTERS>() as u32);
        }
        ((k.dwLowDateTime.wrapping_add(u.dwLowDateTime)) as f64 / 1e4, m.PageFaultCount)
    }
    pub fn report(msg: u32, from: Instant, was: (f64, u32)) -> String {
        let is = now();
        let mut last = from;
        let steps = STEPS.with(|s| {
            s.borrow().iter().map(|(n, t)| {
                let d = (*t - last).as_secs_f64() * 1e3;
                last = *t;
                format!(" {n} {d:.1}")
            }).collect::<String>()
        });
        format!("訊息 {msg:#x}：{steps} 其餘 {:.1}，處理器 {:.0} 毫秒，分頁錯誤 {}", last.elapsed().as_secs_f64() * 1e3, is.0 - was.0, is.1 - was.1)
    }
}
#[cfg(not(feature = "bench"))]
pub mod trace {
    pub fn mark(_: &str) {}
}

extern "system" fn wndproc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let outer = DEPTH.replace(DEPTH.get() + 1) == 0;
    let t = Instant::now();
    note_input(m);
    #[cfg(feature = "bench")]
    let was = if outer { trace::start() } else { Default::default() };
    let r = handle(h, m, w, l).map_or_else(|| unsafe { DefWindowProcW(h, m, w, l) }, LRESULT);
    DEPTH.set(DEPTH.get() - 1);
    // Menus and window dragging run their own loop inside one message; they are not stalls.
    if outer && !matches!(m, WM_SYSCOMMAND | WM_NCLBUTTONDOWN | WM_COMMAND) {
        let ms = t.elapsed().as_secs_f32() * 1e3;
        with(|a| {
            if ms > a.stats.stall {
                a.stats.stall = ms;
                #[cfg(feature = "bench")]
                {
                    a.stats.stall_at = trace::report(m, t, was);
                }
            }
        });
    }
    r
}

/// Notices when another program changes, cuts or replaces the open file.
fn watcher() {
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let Some((tab, token, path, was)) = WATCHED.lock().unwrap().clone() else { continue };
        let note = match Stamp::of_path(&path) {
            Ok(now) if now == was => None,
            Ok(now) if now.id != was.id => Some("檔案已被換成另一個新檔"),
            Ok(now) if now.len > was.len => Some("檔案有新增內容"),
            Ok(now) if now.len < was.len => Some("檔案已被截短"),
            Ok(_) => Some("檔案已被其他程式修改"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some("檔案已被移除或改名"),
            Err(_) => Some("目前連不上這個檔案"),
        };
        // The file may have been saved or replaced while we were looking.
        if WATCHED.lock().unwrap().as_ref().is_none_or(|w| (w.0, w.1, w.3) != (tab, token, was)) {
            continue;
        }
        deliver(tab, Version::Content(token), move |a, i| {
            let buf = &mut a.tabs[i].buf;
            if buf.stamp == Some(was) && buf.external != note {
                buf.external = note;
                a.stats.external_at = note.map(|_| Instant::now());
            }
        });
    }
}

/// Clears away old private copies, once and off the UI thread: after the first complete
/// frame, or some seconds after the window if that one does not come.
pub fn tidy_once() {
    static STARTED: AtomicBool = AtomicBool::new(false);
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    std::thread::spawn(|| {
        if let Some(kept) = crate::files::tidy() {
            post(move |a| a.kept = Some(format!("先前沒有存成的內容保留在 {}", kept.display())));
        }
    });
}

pub fn run() {
    std::panic::set_hook(Box::new(|i| {
        // Only where in the program it happened: never any content.
        let at = i.location().map(|l| format!("{}:{}", l.file(), l.line())).unwrap_or_default();
        if let Ok(dir) = crate::files::data_dir() {
            let _ = std::fs::write(dir.join("crash.txt"), format!("FastEdit {}\n{at}\n", env!("CARGO_PKG_VERSION")));
        }
        let t = wide(format!("程式發生錯誤，必須關閉，沒有存檔的內容無法保留。磁碟上的檔案不受影響。\n\n錯誤位置：{at}"));
        unsafe { MessageBoxW(None, PCWSTR(t.as_ptr()), w!("FastEdit"), MB_ICONERROR) };
    }));
    #[cfg(feature = "bench")]
    crate::boot::mark(crate::boot::At::Ready);
    if let Err(e) = start() {
        message(HWND::default(), &format!("無法啟動\n\n{e}"), MB_ICONERROR);
    }
}

fn start() -> windows::core::Result<()> {
    unsafe {
        let inst: HINSTANCE = GetModuleHandleW(None)?.into();
        let class = w!("FastEditMain");
        RegisterClassExW(&WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_DBLCLKS,
            lpfnWndProc: Some(wndproc),
            hInstance: inst,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(None, IDI_APPLICATION)?,
            lpszClassName: class,
            ..Default::default()
        });
        let style = WS_OVERLAPPEDWINDOW | WS_VSCROLL | WS_CLIPCHILDREN;
        let (d, menu) = (CW_USEDEFAULT, menus()?);
        // Takes dropped files without DragAcceptFiles, which would load shell32 now.
        let h = CreateWindowExW(WS_EX_ACCEPTFILES, class, w!("FastEdit"), style, d, d, d, d, None, Some(menu), Some(inst), None)?;
        MAIN.store(h.0 as isize, Ordering::Relaxed);
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Window);
        let edit = CreateWindowExW(WS_EX_CLIENTEDGE, w!("EDIT"), None, WS_CHILD | WINDOW_STYLE(ES_AUTOHSCROLL as u32), 0, 0, 10, 10, Some(h), None, Some(inst), None)?;
        SendMessageW(edit, WM_SETFONT, Some(WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize)), None);
        FIND.set(edit);
        let mut app = App::new(h, GetDpiForWindow(h) as f32)?;
        let mut r = RECT::default();
        GetClientRect(h, &mut r)?;
        app.size = (r.right as u32, r.bottom as u32);
        APP.with(|a| *a.borrow_mut() = Some(app));
        SetTimer(Some(h), 1, 530, None);

        let args: Vec<_> = std::env::args_os().skip(1).collect();
        #[cfg(feature = "bench")]
        let timed = crate::boot::arguments(&args);
        let _ = ShowWindow(h, SW_SHOWDEFAULT);
        #[cfg(feature = "bench")]
        crate::boot::mark(crate::boot::At::Shown);
        let _ = SetFocus(Some(h));
        #[cfg(feature = "bench")]
        let bench = args.first().is_some_and(|a| a == "--bench") && {
            crate::bench::from_args(&args[1..]);
            true
        };
        #[cfg(not(feature = "bench"))]
        let bench = false;
        #[cfg(feature = "bench")]
        crate::bench::drive(&args);
        let file = args.first().filter(|_| !bench);
        #[cfg(feature = "bench")]
        let file = timed.as_ref().or(file);
        if let Some(p) = file {
            with(|a| a.open(a.id(), PathBuf::from(p), false));
        }
        std::thread::spawn(watcher);
        std::thread::spawn(|| {
            std::thread::sleep(Duration::from_secs(5));
            tidy_once();
        });

        let mut m = MSG::default();
        while GetMessageW(&mut m, None, 0, 0).as_bool() {
            // Keys typed in the find box do not reach the main window.
            note_input(m.message);
            if m.hwnd == edit && matches!(m.message, WM_KEYDOWN | WM_SYSKEYDOWN) {
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                match VIRTUAL_KEY(m.wParam.0 as u16) {
                    VK_RETURN => {
                        find(h, shift);
                        continue;
                    }
                    VK_ESCAPE => {
                        show_find(h, None);
                        continue;
                    }
                    VK_F3 => {
                        find(h, shift);
                        continue;
                    }
                    VK_C if m.message == WM_SYSKEYDOWN => {
                        act(h, |a| a.match_case = !a.match_case);
                        find(h, false);
                        continue;
                    }
                    _ => {}
                }
            }
            let _ = TranslateMessage(&m);
            DispatchMessageW(&m);
        }
        // Closes the private copies, which deletes them.
        if let Some(mut app) = APP.with(|a| a.borrow_mut().take()) {
            let card = std::mem::replace(&mut app.gfx.card, Card::off());
            drop(app);
            // Ending in the middle of a driver's set-up is best avoided. The window is
            // gone by now, so nothing can be waiting for it.
            card.finish(Duration::from_secs(3));
        }
    }
    Ok(())
}
