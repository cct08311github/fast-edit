//! Every command, once: its stable name (from docs/功能對照.md, for settings and macros), menu text and what
//! it does. The menu is built from this table, and menu and keyboard both run a command
//! through `invoke`. Default shortcuts are in `fastedit_core::keys`, under the same names.
use crate::app::{App, Ask};
use crate::edit::Cmd;
use crate::files::wide;
use crate::tab::{After, State};
use crate::window::{act, clipboard, find, finish_composition, invalidate, message, pick_files, show_find, with, zoom};
use fastedit_core::tabs::{Shift, Which};
use fastedit_core::{keys, EditKind, Enc};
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
    Tabs,
    /// The last menu: help, and measurements in builds that have them.
    Help,
    /// Reached by keys only.
    Keys,
}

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
    when(|a| a.tab().buf.state != State::Loading, command(id, name, Group::Encoding, text, run))
}
const fn tab_command(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    command(id, name, Group::Tabs, text, run)
}
/// Ctrl with a digit of the numeric pad; not in the menu.
const fn nth(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    command(id, name, Group::Keys, text, run)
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
    act(h, |a| a.tab_mut().set_encoding(enc));
}

/// Menu entries are in menu order.
pub const COMMANDS: &[Command] = &[
    command(1, "file.new", Group::File, "開新檔案", |h| act(h, |a| a.new_tab())),
    command(2, "file.open", Group::File, "開啟…", |h| {
        let files = pick_files(h);
        act(h, |a| a.open_files(files));
    }),
    when(
        |a| a.tab().buf.path.is_some(),
        command(3, "file.reload", Group::File, "重新載入", |h| {
            act(h, |a| {
                if let Some(p) = a.tab().buf.path.clone() {
                    a.leave(a.id(), After::Open(p))
                }
            })
        }),
    ),
    first(command(4, "file.save", Group::File, "儲存", |h| act(h, |a| a.save(a.id(), None, false, false)))),
    command(5, "file.save_as", Group::File, "另存新檔…", |h| act(h, |a| a.ask(a.id(), Ask::SaveAs))),
    first(command(60, "file.close", Group::File, "關閉", |h| close(h, Which::One))),
    command(61, "file.close_all", Group::File, "全部關閉", |h| close(h, Which::All)),
    command(62, "file.close_others", Group::File, "關閉其他頁籤", |h| close(h, Which::Others)),
    command(63, "file.close_left", Group::File, "關閉左側頁籤", |h| close(h, Which::Left)),
    command(64, "file.close_right", Group::File, "關閉右側頁籤", |h| close(h, Which::Right)),
    command(65, "file.close_unchanged", Group::File, "關閉未變更的頁籤", |h| close(h, Which::Unchanged)),
    command(66, "file.close_unpinned", Group::File, "關閉釘選以外的頁籤", |h| close(h, Which::Unpinned)),
    // Alt+F4 is Windows' own way of closing a window.
    first(keyed("Alt+F4", command(6, "app.exit", Group::File, "結束", |h| act(h, |a| a.quit_asked())))),
    command(10, "edit.undo", Group::Edit, "復原", |h| act(h, |a| a.push(Cmd::Undo))),
    command(11, "edit.redo", Group::Edit, "重做", |h| act(h, |a| a.push(Cmd::Redo))),
    first(command(12, "edit.cut", Group::Edit, "剪下", |h| act(h, |a| a.push(Cmd::Copy { cut: true })))),
    command(13, "edit.copy", Group::Edit, "複製", |h| act(h, |a| a.push(Cmd::Copy { cut: false }))),
    command(14, "edit.paste", Group::Edit, "貼上", |h| {
        if let Some(t) = clipboard(h) {
            act(h, |a| a.push(Cmd::Insert(t, EditKind::Single)));
        }
    }),
    first(command(15, "edit.select_all", Group::Edit, "全選", |h| act(h, |a| a.push(Cmd::SelectAll)))),
    command(20, "search.find", Group::Search, "尋找…", |h| show_find(h, Some(false))),
    command(21, "search.next", Group::Search, "下一筆", |h| find(h, false)),
    command(22, "search.prev", Group::Search, "上一筆", |h| find(h, true)),
    first(command(23, "go.line", Group::Search, "跳到行號…", |h| show_find(h, Some(true)))),
    keyed("Ctrl+滾輪", command(30, "view.zoom_in", Group::View, "放大", |h| zoom(h, 1.0))),
    keyed("", command(31, "view.zoom_out", Group::View, "縮小", |h| zoom(h, -1.0))),
    encoding(50, "encoding.read_utf8", "UTF-8", |h| reread(h, Enc::Utf8)),
    encoding(51, "encoding.read_big5", "Big5", |h| reread(h, Enc::Big5)),
    encoding(52, "encoding.read_gb18030", "GB18030", |h| reread(h, Enc::Gb18030)),
    encoding(53, "encoding.read_utf16le", "UTF-16 LE", |h| reread(h, Enc::Utf16Le)),
    encoding(54, "encoding.read_utf16be", "UTF-16 BE", |h| reread(h, Enc::Utf16Be)),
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
    first(command(41, "help.about", Group::Help, "關於試作版", |h| {
        let t = format!(
            "FastEdit 試作版 {}\n\n用來驗證速度與中文輸入，請先不要拿來編輯重要檔案。\n\n不連網、不自動更新、不收集資料。",
            env!("CARGO_PKG_VERSION")
        );
        message(h, &t, MB_ICONINFORMATION);
    })),
    command(16, "edit.delete", Group::Keys, "刪除", |h| act(h, |a| a.push(Cmd::Delete))),
];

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
    finish_composition(h);
    // Not `act`: a waiting question must not come between choosing the tab and running.
    if with(|a| a.aim(on) && (c.enabled)(a)) == Some(true) {
        if on.is_some() {
            invalidate(h);
        }
        (c.run)(h);
    }
}

pub fn label(c: &Command) -> String {
    match c.shown.or_else(|| keys::shown(c.name)) {
        Some(k) if !k.is_empty() => format!("{}\t{k}", c.text),
        _ => c.text.into(),
    }
}
/// Ticks what is so now, in a menu about to be shown.
pub fn tick(menu: HMENU) {
    for c in COMMANDS {
        let on = with(|a| (c.checked)(a)) == Some(true);
        // Does nothing for a command that is not in this menu.
        let _ = unsafe { CheckMenuItem(menu, c.id as u32, (MF_BYCOMMAND | if on { MF_CHECKED } else { MF_UNCHECKED }).0) };
    }
}
pub fn menus() -> windows::core::Result<HMENU> {
    unsafe {
        let bar = CreateMenu()?;
        for (group, title) in MENUS {
            let m = CreatePopupMenu()?;
            for (i, c) in COMMANDS.iter().filter(|c| c.group == group).enumerate() {
                if c.gap && i > 0 {
                    AppendMenuW(m, MF_SEPARATOR, 0, PCWSTR::null())?;
                }
                let t = wide(label(c));
                AppendMenuW(m, MF_STRING, c.id as usize, PCWSTR(t.as_ptr()))?;
            }
            let t = wide(title);
            AppendMenuW(bar, MF_POPUP, m.0 as usize, PCWSTR(t.as_ptr()))?;
        }
        Ok(bar)
    }
}

#[cfg(test)]
mod tests;
