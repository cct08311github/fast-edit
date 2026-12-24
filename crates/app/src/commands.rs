//! Every command, once: its stable name (from docs/功能對照.md, for settings and macros), menu text and what
//! it does. The menu is built from this table, and menu and keyboard both run a command
//! through `invoke`. Default shortcuts are in `fastedit_core::keys`, under the same names.
use crate::app::{App, Ask};
use crate::edit::Cmd;
use crate::files::wide;
use crate::tab::{After, State};
use crate::window::{act, clipboard, find, message, pick_file, show_find, with, zoom};
use fastedit_core::{keys, EditKind, Enc};
use windows::core::PCWSTR;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Group {
    File,
    Edit,
    Search,
    View,
    Encoding,
    /// The last menu: help, and measurements in builds that have them.
    Help,
    /// Reached by keys only.
    Keys,
}

/// The menus, in the order of the menu bar.
const MENUS: [(Group, &str); 6] = [
    (Group::File, "檔案(&F)"),
    (Group::Edit, "編輯(&E)"),
    (Group::Search, "搜尋(&S)"),
    (Group::View, "檢視(&V)"),
    (Group::Encoding, "編碼(&N)"),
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
    /// Runs while the app is not borrowed, because dialogs pump messages.
    pub run: fn(HWND),
}

const fn command(id: u16, name: &'static str, group: Group, text: &'static str, run: fn(HWND)) -> Command {
    Command { id, name, text, group, gap: false, shown: None, enabled: |_| true, run }
}
/// The first of a block in its menu.
const fn first(c: Command) -> Command {
    Command { gap: true, ..c }
}
const fn when(enabled: fn(&App) -> bool, c: Command) -> Command {
    Command { enabled, ..c }
}
const fn keyed(shown: &'static str, c: Command) -> Command {
    Command { shown: Some(shown), ..c }
}
const fn encoding(id: u16, name: &'static str, text: &'static str, run: fn(HWND)) -> Command {
    when(|a| a.tab().buf.state != State::Loading, command(id, name, Group::Encoding, text, run))
}
fn reread(h: HWND, enc: Enc) {
    act(h, |a| a.tab_mut().set_encoding(enc));
}

/// Menu entries are in menu order.
pub const COMMANDS: &[Command] = &[
    command(1, "file.new", Group::File, "開新檔案", |h| act(h, |a| a.leave(a.id(), After::New))),
    command(2, "file.open", Group::File, "開啟…", |h| {
        // The dialog is for the tab that was on screen when it was asked for.
        let tab = with(|a| a.id());
        if let (Some(tab), Some(p)) = (tab, pick_file(h, false)) {
            act(h, |a| a.leave(tab, After::Open(p)));
        }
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
    // Alt+F4 is Windows' own way of closing a window.
    first(keyed("Alt+F4", command(6, "app.exit", Group::File, "結束", |h| act(h, |a| a.leave(a.id(), After::Quit))))),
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
    if with(|a| (c.enabled)(a)) == Some(true) {
        (c.run)(h);
    }
}

fn label(c: &Command) -> String {
    match c.shown.or_else(|| keys::shown(c.name)) {
        Some(k) if !k.is_empty() => format!("{}\t{k}", c.text),
        _ => c.text.into(),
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
