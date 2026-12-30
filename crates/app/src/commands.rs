//! Every command, once: its stable name (from docs/功能對照.md, for settings and macros), menu text and what
//! it does. The menu is built from this table, and menu and keyboard both run a command
//! through `invoke`. Default shortcuts are in `fastedit_core::keys`, under the same names.
use crate::app::{App, Ask};
use crate::edit::Cmd;
use crate::files::wide;
use crate::tab::After;
use crate::conversion::Action;
use fastedit_core::convert::{Eol, Target};
use crate::text::plain;
use crate::window::{act, clipboard, find, finish_composition, invalidate, message, pick_files, set_clipboard, show_find, with, zoom};
use fastedit_core::tabs::{Shift, Which};
use fastedit_core::tabstrip::menu_text;
use fastedit_core::{keys, Enc};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::mem::size_of;
use std::path::Path;
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    File,
    Edit,
    Search,
    View,
    Encoding,
    ReadExtra,
    ConvertExtra,
    Tabs,
    /// A menu within the file menu, which also lists the files.
    Recent,
    /// The last menu: help, and measurements in builds that have them.
    Help,
    /// Reached by keys only.
    Keys,
}

/// The licences of what is built into the program: the tab's name and its text.
pub const NOTICES: (&str, &str) = ("第三方授權", include_str!("../../../THIRD-PARTY-LICENSES.txt"));

pub fn about_text() -> String {
    format!(
        "FastEdit 試作版 {}\n\n用來驗證速度與中文輸入，請先不要拿來編輯重要檔案。\n不連網、不自動更新、不收集資料。\n\n第三方元件的授權全文見「{}」。\n\n{}",
        env!("CARGO_PKG_VERSION"),
        NOTICES.0,
        include_str!("../../../LICENSE"),
    )
}

/// Characters of a path in the recent menu.
const RECENT_WIDTH: usize = 80;
/// Set on the recent menu to know it by.
const RECENT_MARK: usize = 1;

/// The menus, in the order of the menu bar.
const MENUS: [(Group, &str); 7] = [
    (Group::File, "檔案(&F)"),
    (Group::Edit, "編輯(&E)"),
    (Group::Search, "搜尋(&S)"),
    (Group::View, "檢視(&V)"),
    (Group::Encoding, "編碼(&N)"),
    (Group::Tabs, "頁籤(&B)"),
    (Group::Help, if cfg!(feature = "bench") { "量測(&T)" } else { "說明(&H)" }),
];

pub struct Command {
    /// Number in the menu's `WM_COMMAND`; tools/bench-ci.ps1 relies on 2 opening a file.
    pub id: u16,
    pub name: &'static str,
    pub text: &'static str,
    pub group: Group,
    /// A line above it in its menu.
    pub gap: bool,
    /// Shortcut text in the menu, for what the table of keys does not say.
    pub shown: Option<&'static str>,
    /// Whether it can be used now.
    pub enabled: fn(&App) -> bool,
    /// Whether its menu entry shows a tick.
    pub checked: fn(&App) -> bool,
    /// Runs while the app is not borrowed, because dialogs pump messages.
    pub run: fn(HWND),
}

const fn command(id: u16, name: &'static str, group: Group, text: &'static str, run: fn(HWND)) -> Command {
    Command { id, name, text, group, gap: false, shown: None, enabled: |_| true, checked: |_| false, run }
}
/// The first of a block in its menu.
const fn first(c: Command) -> Command {
    Command { gap: true, ..c }
}
const fn when(enabled: fn(&App) -> bool, c: Command) -> Command {
    Command { enabled, ..c }
}
const fn checked(checked: fn(&App) -> bool, c: Command) -> Command {
    Command { checked, ..c }
}
const fn keyed(shown: &'static str, c: Command) -> Command {
    Command { shown: Some(shown), ..c }
}
const fn encoding(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    when(App::can_change_format, command(id, name, Group::Encoding, text, run))
}
const fn tab_command(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    command(id, name, Group::Tabs, text, run)
}
/// Ctrl with a digit of the numeric pad; not in the menu.
const fn nth(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    command(id, name, Group::Keys, text, run)
}
/// An entry of the recent list, which its menu writes for itself.
const fn recent(id: u16, name: &'static str, run: fn(HWND)) -> Command {
    command(id, name, Group::Keys, "最近開啟的檔案", run)
}
fn has_file(a: &App) -> bool {
    a.tab().file().is_some()
}
/// Puts a part of the current tab's path on the clipboard, exactly as it is.
fn copy(h: HWND, part: fn(&Path) -> Option<&OsStr>) {
    let text: Option<Vec<u16>> = with(|a| a.tab().file().and_then(|p| part(p)).map(|s| s.encode_wide().collect())).flatten();
    if let Some(t) = text {
        if !set_clipboard(h, &t) {
            message(h, "無法寫入剪貼簿", MB_ICONWARNING);
        }
    }
}
fn close(h: HWND, which: Which) {
    act(h, |a| a.close(which));
}
fn shift(h: HWND, to: Shift) {
    act(h, |a| a.move_tab(to));
}
fn color(h: HWND, to: u8) {
    act(h, |a| a.set_color(to));
}
fn cycle(h: HWND, back: bool) {
    let held = unsafe { GetKeyState(VK_CONTROL.0 as i32) } < 0;
    act(h, |a| {
        a.cycle(back);
        // Chosen from the menu, there is no Ctrl to let go.
        if !held {
            a.recent.release();
        }
    });
}
fn reread(h: HWND, enc: Enc) {
    act(h, |a| a.change_format(Action::Read(enc)));
}
fn convert(h: HWND, enc: Enc, bom: bool) {
    rewrite(h, Target::Encoding { enc, bom });
}
fn rewrite(h: HWND, target: Target) {
    act(h, |a| a.change_format(Action::Rewrite(target)));
}
fn ansi() -> (u32, Option<Enc>) {
    // SAFETY: GetACP takes no pointers and reads the system code page.
    let cp = unsafe { windows::Win32::Globalization::GetACP() };
    (cp, Enc::from_code_page(cp))
}
fn system(h: HWND, write: bool) {
    let (cp, enc) = ansi();
    match enc {
        Some(enc) if write => convert(h, enc, false),
        Some(enc) => reread(h, enc),
        None => act(h, |a| a.ask(a.id(), Ask::error(crate::diagnostics::Stage::Convert, None, format!("不支援這台電腦的 ANSI 字碼頁 {cp}，文件未變更。")))),
    }
}

const READ_MORE: &str = "用其他字元集重新解讀";
const CONVERT_MORE: &str = "轉換成其他字元集";

/// One pair of stable commands per explicitly selected character set.
macro_rules! commands {
    ([$($entry:tt)*] $($id:literal, $key:literal, $enc:ident;)*) => {
        &[$($entry)* $(
            when(App::can_change_format, command($id, concat!("encoding.read_", $key), Group::ReadExtra, Enc::$enc.name(), |h| reread(h, Enc::$enc))),
            when(App::can_change_format, command(100 + $id, concat!("encoding.convert_", $key), Group::ConvertExtra, Enc::$enc.name(), |h| convert(h, Enc::$enc, false))),
        )*]
    };
}

/// Menu entries are in menu order.
pub const COMMANDS: &[Command] = commands! { [
    command(1, "file.new", Group::File, "開新檔案", |h| act(h, |a| a.new_tab())),
    command(2, "file.open", Group::File, "開啟…", |h| {
        let files = pick_files(h);
        act(h, |a| a.open_files(files));
    }),
    when(
        |a| !a.tab().buf.writing() && (a.tab().buf.path.is_some() || a.tab().buf.dormant_draft()),
        command(3, "file.reload", Group::File, "重新載入", |h| {
            act(h, |a| {
                if a.tab().buf.dormant_draft() {
                    a.resume_file();
                } else if let Some(p) = a.tab().buf.path.clone() {
                    a.leave(a.id(), After::Open(p))
                }
            })
        }),
    ),
    first(when(|a| a.tab().buf.can_save(), command(4, "file.save", Group::File, "儲存", |h| act(h, |a| a.save(a.id(), None, false))))),
    when(|a| a.tab().buf.can_save(), command(5, "file.save_as", Group::File, "另存新檔…", |h| act(h, |a| a.ask(a.id(), Ask::SaveAs)))),
    when(App::can_save_all, command(150, "file.save_all", Group::File, "全部儲存", |h| act(h, App::save_all))),
    when(|a| a.tab().buf.can_save(), command(151, "file.save_copy", Group::File, "另存複本…", |h| crate::window::destination(h, false))),
    when(App::can_manage_file, command(152, "file.rename", Group::File, "重新命名…", |h| crate::window::destination(h, true))),
    first(command(153, "file.open_window", Group::File, "在新視窗開啟", |h| act(h, |a| a.separate_window(false)))),
    command(154, "file.move_window", Group::File, "移到新視窗", |h| act(h, |a| a.separate_window(true))),
    first(command(60, "file.close", Group::File, "關閉", |h| close(h, Which::One))),
    command(61, "file.close_all", Group::File, "全部關閉", |h| close(h, Which::All)),
    command(62, "file.close_others", Group::File, "關閉其他頁籤", |h| close(h, Which::Others)),
    command(63, "file.close_left", Group::File, "關閉左側頁籤", |h| close(h, Which::Left)),
    command(64, "file.close_right", Group::File, "關閉右側頁籤", |h| close(h, Which::Right)),
    command(65, "file.close_unchanged", Group::File, "關閉未變更的頁籤", |h| close(h, Which::Unchanged)),
    command(66, "file.close_unpinned", Group::File, "關閉釘選以外的頁籤", |h| close(h, Which::Unpinned)),
    first(when(|a| !a.closed.is_empty(), command(7, "file.reopen", Group::File, "復原關閉的頁籤", |h| act(h, |a| a.reopen())))),
    when(|a| !a.recent_files.files.is_empty(), command(120, "recent.open_all", Group::Recent, "全部開啟", |h| act(h, |a| a.open_all_recent()))),
    when(|a| !a.recent_files.files.is_empty() || !a.closed.is_empty(), command(121, "recent.clear", Group::Recent, "清除最近開啟與復原紀錄（含未存檔內容）", |h| {
        let Some(kept) = with(|a| a.closed.has_content()) else { return };
        if kept && message(h, "已關閉的頁籤還有未存檔的內容。清除後就無法復原這些內容。要清除最近開啟與復原紀錄嗎？",
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) != IDYES {
            return;
        }
        act(h, |a| { a.forget_if_safe(kept); });
    })),
    checked(|a| !a.recent_files.on, command(122, "recent.toggle", Group::Recent, "停用最近開啟清單", |h| act(h, |a| {
        a.toggle_recent();
    }))),
    recent(1001, "recent.1", |h| act(h, |a| a.open_recent(0))),
    recent(1002, "recent.2", |h| act(h, |a| a.open_recent(1))),
    recent(1003, "recent.3", |h| act(h, |a| a.open_recent(2))),
    recent(1004, "recent.4", |h| act(h, |a| a.open_recent(3))),
    recent(1005, "recent.5", |h| act(h, |a| a.open_recent(4))),
    recent(1006, "recent.6", |h| act(h, |a| a.open_recent(5))),
    recent(1007, "recent.7", |h| act(h, |a| a.open_recent(6))),
    recent(1008, "recent.8", |h| act(h, |a| a.open_recent(7))),
    recent(1009, "recent.9", |h| act(h, |a| a.open_recent(8))),
    recent(1010, "recent.10", |h| act(h, |a| a.open_recent(9))),
    first(command(155, "session.load", Group::File, "載入工作階段…", |h| crate::window::session_file(h, false))),
    command(156, "session.save", Group::File, "儲存工作階段…", |h| crate::window::session_file(h, true)),
    // Alt+F4 is Windows' own way of closing a window.
    first(when(App::can_change_backup, checked(App::backup_enabled, command(123, "file.backup", Group::File, "在本機備份未儲存的修改", |h| {
        let Some(enabled) = with(|a| a.backup_enabled()) else { return };
        let note = if enabled {
            "要停用備份並清除本機未儲存的備份嗎？\n\n編輯中的內容會保留在視窗裡，結束程式時會詢問是否儲存。刪除不保證無法從磁碟救回。"
        } else {
            "要開啟備份嗎？\n\n未儲存的修改會留在這台電腦。備份成功後，結束程式不再逐一詢問，下次開啟時自動還原。"
        };
        if message(h, note, MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2) == IDYES {
            act(h, |a| a.set_backup(!enabled));
        }
    })))),
    first(keyed("Alt+F4", command(6, "app.exit", Group::File, "結束", |h| act(h, |a| a.quit_asked())))),
    command(10, "edit.undo", Group::Edit, "復原", |h| act(h, |a| a.push(Cmd::Undo))),
    command(11, "edit.redo", Group::Edit, "重做", |h| act(h, |a| a.push(Cmd::Redo))),
    first(command(12, "edit.cut", Group::Edit, "剪下", |h| act(h, |a| a.push(Cmd::Copy { cut: true })))),
    command(13, "edit.copy", Group::Edit, "複製", |h| act(h, |a| a.push(Cmd::Copy { cut: false }))),
    command(14, "edit.paste", Group::Edit, "貼上", |h| {
        if with(App::ready_for_paste) != Some(true) {
            invalidate(h);
            return;
        }
        if let Some(t) = clipboard(h) {
            act(h, |a| a.push(Cmd::Paste(t.into())));
        }
    }),
    first(command(15, "edit.select_all", Group::Edit, "全選", |h| act(h, |a| a.push(Cmd::SelectAll)))),
    first(when(|a| a.tab().buf.fixed.is_none(), checked(|a| a.tab().buf.read_only,
        command(157, "readonly.toggle", Group::Edit, "目前文件唯讀", |h| act(h, |a| a.set_read_only(false, !a.tab().buf.read_only)))))),
    command(158, "readonly.all", Group::Edit, "全部文件唯讀", |h| act(h, |a| a.set_read_only(true, true))),
    command(159, "readonly.clear_all", Group::Edit, "取消全部文件唯讀", |h| act(h, |a| a.set_read_only(true, false))),
    when(App::can_manage_file, checked(|a| a.tab().buf.locked,
        command(160, "readonly.attribute", Group::Edit, "Windows 唯讀屬性…", crate::window::attribute))),
    command(20, "search.find", Group::Search, "尋找…", |h| show_find(h, Some(false))),
    command(21, "search.next", Group::Search, "下一筆", |h| find(h, false)),
    command(22, "search.prev", Group::Search, "上一筆", |h| find(h, true)),
    first(command(23, "go.line", Group::Search, "跳到行號…", |h| show_find(h, Some(true)))),
    keyed("Ctrl+滾輪", command(30, "view.zoom_in", Group::View, "放大", |h| zoom(h, 1.0))),
    keyed("", command(31, "view.zoom_out", Group::View, "縮小", |h| zoom(h, -1.0))),
    encoding(50, "encoding.read_utf8", "用 UTF-8（自動辨識 BOM） 重新解讀", |h| reread(h, Enc::Utf8)),
    encoding(51, "encoding.read_big5", "用 Big5 重新解讀", |h| reread(h, Enc::Big5)),
    encoding(52, "encoding.read_gb18030", "用 GB18030（含 GB2312） 重新解讀", |h| reread(h, Enc::Gb18030)),
    encoding(53, "encoding.read_utf16le", "用 UTF-16 LE 重新解讀", |h| reread(h, Enc::Utf16Le)),
    encoding(54, "encoding.read_utf16be", "用 UTF-16 BE 重新解讀", |h| reread(h, Enc::Utf16Be)),
    encoding(55, "encoding.read_ansi", "用 ANSI 重新解讀", |h| system(h, false)),
    first(encoding(130, "encoding.convert_utf8", "轉換成 UTF-8（無 BOM）", |h| convert(h, Enc::Utf8, false))),
    encoding(131, "encoding.convert_utf8_bom", "轉換成 UTF-8（有 BOM）", |h| convert(h, Enc::Utf8, true)),
    encoding(132, "encoding.convert_utf16le", "轉換成 UTF-16 LE（有 BOM）", |h| convert(h, Enc::Utf16Le, true)),
    encoding(133, "encoding.convert_utf16le_no_bom", "轉換成 UTF-16 LE（無 BOM）", |h| convert(h, Enc::Utf16Le, false)),
    encoding(134, "encoding.convert_utf16be", "轉換成 UTF-16 BE（有 BOM）", |h| convert(h, Enc::Utf16Be, true)),
    encoding(135, "encoding.convert_utf16be_no_bom", "轉換成 UTF-16 BE（無 BOM）", |h| convert(h, Enc::Utf16Be, false)),
    encoding(136, "encoding.convert_big5", "轉換成 Big5", |h| convert(h, Enc::Big5, false)),
    encoding(137, "encoding.convert_gb18030", "轉換成 GB18030（含 GB2312）", |h| convert(h, Enc::Gb18030, false)),
    encoding(138, "encoding.convert_ansi", "轉換成 ANSI", |h| system(h, true)),
    first(encoding(140, "eol.crlf", "換行轉成 Windows（CRLF）", |h| rewrite(h, Target::Newlines(Eol::CrLf)))),
    encoding(141, "eol.lf", "換行轉成 Unix（LF）", |h| rewrite(h, Target::Newlines(Eol::Lf))),
    encoding(142, "eol.cr", "換行轉成 Macintosh（CR）", |h| rewrite(h, Target::Newlines(Eol::Cr))),
    tab_command(70, "tab.next", "下一個頁籤", |h| act(h, |a| a.step(false))),
    tab_command(71, "tab.prev", "上一個頁籤", |h| act(h, |a| a.step(true))),
    tab_command(72, "tab.switch_next", "切換到最近用過的頁籤", |h| cycle(h, false)),
    tab_command(73, "tab.switch_prev", "反向切換", |h| cycle(h, true)),
    first(tab_command(74, "tab.first", "第一個頁籤", |h| act(h, |a| a.activate_end(false)))),
    tab_command(75, "tab.last", "最後一個頁籤", |h| act(h, |a| a.activate_end(true))),
    first(tab_command(76, "tab.move_next", "頁籤往後移", |h| shift(h, Shift::Next))),
    tab_command(77, "tab.move_prev", "頁籤往前移", |h| shift(h, Shift::Prev)),
    tab_command(78, "tab.move_first", "頁籤移到最前", |h| shift(h, Shift::First)),
    tab_command(79, "tab.move_last", "頁籤移到最後", |h| shift(h, Shift::Last)),
    first(checked(|a| a.tab().mark.pinned, tab_command(100, "tab.pin", "釘選頁籤", |h| act(h, |a| a.toggle_pin(a.id()))))),
    first(checked(|a| a.tab().mark.color == 1, tab_command(101, "tab.color_1", "標色 1（橘）", |h| color(h, 1)))),
    checked(|a| a.tab().mark.color == 2, tab_command(102, "tab.color_2", "標色 2（綠）", |h| color(h, 2))),
    checked(|a| a.tab().mark.color == 3, tab_command(103, "tab.color_3", "標色 3（青）", |h| color(h, 3))),
    checked(|a| a.tab().mark.color == 4, tab_command(104, "tab.color_4", "標色 4（紫）", |h| color(h, 4))),
    checked(|a| a.tab().mark.color == 5, tab_command(105, "tab.color_5", "標色 5（桃紅）", |h| color(h, 5))),
    when(|a| a.tab().mark.color != 0, tab_command(106, "tab.color_none", "移除顏色", |h| color(h, 0))),
    first(checked(|a| !a.strip.single, tab_command(107, "tab.multi_row", "多列顯示頁籤", |h| act(h, |a| a.toggle_rows())))),
    tab_command(108, "tab.list", "全部頁籤…", |h| crate::mouse::list_tabs(h)),
    first(when(has_file, tab_command(110, "copy.path", "複製完整路徑", |h| copy(h, |p| Some(p.as_os_str()))))),
    when(has_file, tab_command(111, "copy.name", "複製檔名", |h| copy(h, |p| p.file_name()))),
    when(has_file, tab_command(112, "copy.folder", "複製資料夾路徑", |h| copy(h, |p| p.parent().map(Path::as_os_str)))),
    nth(81, "tab.1", "第 1 個頁籤", |h| act(h, |a| a.activate_at(0))),
    nth(82, "tab.2", "第 2 個頁籤", |h| act(h, |a| a.activate_at(1))),
    nth(83, "tab.3", "第 3 個頁籤", |h| act(h, |a| a.activate_at(2))),
    nth(84, "tab.4", "第 4 個頁籤", |h| act(h, |a| a.activate_at(3))),
    nth(85, "tab.5", "第 5 個頁籤", |h| act(h, |a| a.activate_at(4))),
    nth(86, "tab.6", "第 6 個頁籤", |h| act(h, |a| a.activate_at(5))),
    nth(87, "tab.7", "第 7 個頁籤", |h| act(h, |a| a.activate_at(6))),
    nth(88, "tab.8", "第 8 個頁籤", |h| act(h, |a| a.activate_at(7))),
    nth(89, "tab.9", "第 9 個頁籤", |h| act(h, |a| a.activate_at(8))),
    #[cfg(feature = "bench")]
    command(40, "tools.bench", Group::Help, "執行速度量測…", |h| crate::bench::ask(h)),
    first(command(41, "help.about", Group::Help, "關於 FastEdit", |h| {
        message(h, &about_text(), MB_ICONINFORMATION);
    })),
    command(42, "help.licences", Group::Help, NOTICES.0, |h| act(h, |a| a.show_builtin(NOTICES.0, NOTICES.1))),
    command(16, "edit.delete", Group::Keys, "刪除", |h| act(h, |a| a.push(Cmd::Delete))),
]
    200, "shift_jis", ShiftJis;
    201, "euc_kr", EucKr;
    202, "windows1250", Windows1250;
    203, "windows1251", Windows1251;
    204, "windows1252", Windows1252;
    205, "windows1253", Windows1253;
    206, "windows1254", Windows1254;
    207, "windows1255", Windows1255;
    208, "windows1256", Windows1256;
    209, "windows1257", Windows1257;
    210, "windows1258", Windows1258;
    211, "iso8859_2", Iso8859_2;
    212, "iso8859_3", Iso8859_3;
    213, "iso8859_4", Iso8859_4;
    214, "iso8859_5", Iso8859_5;
    215, "iso8859_6", Iso8859_6;
    216, "iso8859_7", Iso8859_7;
    217, "iso8859_8", Iso8859_8;
    218, "iso8859_13", Iso8859_13;
    219, "iso8859_14", Iso8859_14;
    220, "iso8859_15", Iso8859_15;
    221, "koi8_r", Koi8R;
    222, "koi8_u", Koi8U;
    223, "mac_cyrillic", MacCyrillic;
    224, "oem866", Oem866;
    225, "windows874", Windows874;
};

pub fn by_id(id: usize) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.id as usize == id)
}
pub fn by_name(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}
/// The command that held keys stand for.
pub fn for_keys(held: keys::Chord) -> Option<&'static Command> {
    keys::command(held).and_then(by_name)
}

/// The one way a command is run.
pub fn invoke(h: HWND, c: &Command) {
    invoke_on(h, c, None);
}
/// From a menu: `on` is the tab that was on screen, or clicked, when it was opened.
pub fn invoke_on(h: HWND, c: &Command, on: Option<u64>) {
    // Text being composed belongs where it was typed, before anything moves.
    if !finish_composition(h) {
        return;
    }
    // Not `act`: a waiting question must not come between choosing the tab and running.
    let Some(Some(enabled)) = with(|a| a.aim(on).then(|| (c.enabled)(a))) else { return };
    // Restoring the menu's target changes the screen even if its command is now disabled.
    if on.is_some() {
        invalidate(h);
    }
    if enabled && on.is_some() && c.name == "recent.open_all" {
        // A background open can change the live list while the menu is up.
        // The whole-list command follows the same snapshot as numbered items.
        act(h, |a| a.open_shown_recent());
    } else if enabled {
        (c.run)(h);
    }
}

fn ansi_label(c: &Command, cp: u32, enc: Option<Enc>) -> String {
    let name = enc.map_or_else(|| format!("{cp}，未支援"), |e| e.name().to_string());
    c.text.replace("ANSI", &format!("ANSI（{name}）"))
}

pub fn label(c: &Command) -> String {
    if matches!(c.name, "encoding.read_ansi" | "encoding.convert_ansi") {
        let (cp, enc) = ansi();
        return ansi_label(c, cp, enc);
    }
    match c.shown.or_else(|| keys::shown(c.name)) {
        Some(k) if !k.is_empty() => format!("{}\t{k}", c.text),
        _ => c.text.into(),
    }
}
/// Brings a menu about to be shown up to date: the recent files, and the ticks.
pub fn about_to_show(menu: HMENU) {
    // The recent menu says so itself. What numbers a menu holds proves nothing.
    let mut info = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_MENUDATA, ..Default::default() };
    if unsafe { GetMenuInfo(menu, &mut info) }.is_ok() && info.dwMenuData == RECENT_MARK {
        fill_recent(menu);
    }
    for c in COMMANDS {
        // Reentrant notifications may arrive while the app is borrowed.
        // Keep both previous flags if there is no current value to display.
        let Some((on, enabled)) = with(|a| ((c.checked)(a), (c.enabled)(a))) else { return };
        let flag = if enabled { MF_ENABLED } else { MF_GRAYED };
        let _ = unsafe { EnableMenuItem(menu, c.id as u32, MF_BYCOMMAND | flag) };
        // Does nothing for a command that is not in this menu.
        let _ = unsafe { CheckMenuItem(menu, c.id as u32, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0) };
    }
}
/// Writes the recent menu anew: the files, then its commands. Text only; no file is
/// looked at.
fn fill_recent(menu: HMENU) {
    let Some(files) = with(|a| {
        a.recent_shown = a.recent_files.files.clone();
        a.recent_shown.clone()
    }) else {
        return;
    };
    unsafe {
        while GetMenuItemCount(Some(menu)) > 0 {
            if DeleteMenu(menu, 0, MF_BYPOSITION).is_err() {
                return;
            }
        }
        for (i, (p, c)) in files.iter().zip(COMMANDS.iter().filter(|c| c.name.starts_with("recent.") && c.group == Group::Keys)).enumerate() {
            let t = wide(format!("&{} {}", (i + 1) % 10, menu_text(&plain(&p.to_string_lossy()), RECENT_WIDTH)));
            let _ = AppendMenuW(menu, MF_STRING, c.id as usize, PCWSTR(t.as_ptr()));
        }
        if !files.is_empty() {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        }
        for c in COMMANDS.iter().filter(|c| c.group == Group::Recent) {
            let _ = append(menu, c.name);
        }
    }
}
/// Greyed when it cannot be used now. While that cannot be told, as before the window
/// is up, it is left usable; running it asks again.
fn greyed(c: &Command) -> MENU_ITEM_FLAGS {
    if with(|a| (c.enabled)(a)) == Some(false) { MF_GRAYED } else { MENU_ITEM_FLAGS(0) }
}
/// Adds the command of this name to a menu, or a line if there is none.
pub fn append(menu: HMENU, name: &str) -> windows::core::Result<()> {
    unsafe {
        match by_name(name) {
            Some(c) => {
                let t = wide(label(c));
                AppendMenuW(menu, MF_STRING | greyed(c), c.id as usize, PCWSTR(t.as_ptr()))
            }
            None => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
        }
    }
}
/// Owns the whole menu tree until Windows takes it. A borrowed HMENU from
/// WM_INITMENUPOPUP must never be wrapped here.
pub struct Menu(HMENU);

impl Menu {
    pub fn popup() -> windows::core::Result<Self> {
        unsafe { CreatePopupMenu() }.map(Self)
    }

    pub fn raw(&self) -> HMENU {
        self.0
    }

    pub fn attach(&self, title: &str, child: Menu) -> windows::core::Result<()> {
        let title = wide(title);
        // SAFETY: both menus are live, and the terminated title lasts through the call.
        unsafe { AppendMenuW(self.0, MF_POPUP, child.0.0 as usize, PCWSTR(title.as_ptr()))? };
        std::mem::forget(child); // DestroyMenu on the parent now destroys the child.
        Ok(())
    }

    /// Create an unshown window with no menu. Even a failure during
    /// WM_CREATE can then only destroy the window, never this tree.
    pub fn into_window(self, create: impl FnOnce() -> windows::core::Result<HWND>) -> windows::core::Result<HWND> {
        let h = create()?;
        // SAFETY: the new window and this menu both belong to this thread.
        if let Err(e) = unsafe { SetMenu(h, Some(self.0)) } {
            let _ = unsafe { DestroyWindow(h) };
            return Err(e);
        }
        std::mem::forget(self); // DestroyWindow now destroys the tree.
        Ok(h)
    }
}

impl Drop for Menu {
    fn drop(&mut self) {
        // SAFETY: ownership has not passed to a parent menu or a window.
        let _ = unsafe { DestroyMenu(self.0) };
    }
}

/// A menu of the commands of the names given.
pub fn submenu(names: impl Iterator<Item = &'static str>) -> windows::core::Result<Menu> {
    let m = Menu::popup()?;
    for name in names {
        append(m.raw(), name)?;
    }
    Ok(m)
}
/// The menu of recent files, marked as such; the files are written when it is shown.
pub fn recent_menu() -> windows::core::Result<Menu> {
    let m = submenu(COMMANDS.iter().filter(|c| c.group == Group::Recent).map(|c| c.name))?;
    let info = MENUINFO { cbSize: size_of::<MENUINFO>() as u32, fMask: MIM_MENUDATA, dwMenuData: RECENT_MARK, ..Default::default() };
    unsafe { SetMenuInfo(m.raw(), &info)? };
    Ok(m)
}
/// The title of the recent files' menu, and where it hangs.
pub const RECENT_MENU: &str = "最近開啟";
pub fn menus() -> windows::core::Result<Menu> {
    unsafe {
        let bar = Menu(CreateMenu()?);
        for (group, title) in MENUS {
            let m = Menu::popup()?;
            for (i, c) in COMMANDS.iter().filter(|c| c.group == group).enumerate() {
                if c.gap && i > 0 {
                    AppendMenuW(m.raw(), MF_SEPARATOR, 0, PCWSTR::null())?;
                }
                let t = wide(label(c));
                AppendMenuW(m.raw(), MF_STRING, c.id as usize, PCWSTR(t.as_ptr()))?;
                let extra = |which| submenu(COMMANDS.iter().filter(|c| c.group == which).map(|c| c.name));
                let (inner, title) = match c.name {
                    "file.reopen" => (recent_menu()?, RECENT_MENU),
                    "encoding.read_ansi" => (extra(Group::ReadExtra)?, READ_MORE),
                    "encoding.convert_ansi" => (extra(Group::ConvertExtra)?, CONVERT_MORE),
                    _ => continue,
                };
                m.attach(title, inner)?;
            }
            bar.attach(title, m)?;
        }
        Ok(bar)
    }
}

#[cfg(test)]
mod tests;
