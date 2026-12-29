//! The keys and the menu are as they were, plus the other Notepad++ keys for the same commands.
use super::*;
use crate::edit::editing_key;
use fastedit_core::keys::{Chord, Mods, DEFAULTS};

#[test]
fn names_and_numbers_are_unique() {
    for (i, c) in COMMANDS.iter().enumerate() {
        assert!(COMMANDS[i + 1..].iter().all(|d| d.name != c.name && d.id != c.id), "{}", c.name);
    }
}

#[test]
fn every_shortcut_has_its_command() {
    for b in DEFAULTS {
        assert!(by_name(b.command).is_some(), "{}", b.command);
    }
}

#[test]
fn shortcuts_run_their_commands() {
    const C: u8 = 1;
    const S: u8 = 2;
    const A: u8 = 4;
    let id = |vk: VIRTUAL_KEY, held: u8| {
        let mods = Mods { ctrl: held & C != 0, shift: held & S != 0, alt: held & A != 0 };
        for_keys(Chord { mods, key: vk.0 }).map(|c| c.id)
    };
    use windows::Win32::UI::Input::KeyboardAndMouse::*;
    // The numbers are the ones the menu has always sent.
    let table = [
        (VK_N, C, 1), (VK_O, C, 2), (VK_F5, 0, 3), (VK_R, C, 3), (VK_S, C, 4), (VK_S, C | S, 150), (VK_F6, A, 153), (VK_S, C | A, 5), (VK_S, C | A | S, 5),
        (VK_Z, C, 10), (VK_BACK, A, 10), (VK_Z, C | S, 11), (VK_Y, C, 11), (VK_X, C, 12), (VK_DELETE, S, 12), (VK_C, C, 13), (VK_INSERT, C, 13),
        (VK_V, C, 14), (VK_INSERT, S, 14), (VK_A, C, 15), (VK_F, C, 20), (VK_F3, 0, 21), (VK_F3, C, 21), (VK_F3, S, 22),
        (VK_G, C, 23), (VK_OEM_PLUS, C, 30), (VK_OEM_PLUS, C | S, 30), (VK_ADD, C, 30), (VK_OEM_MINUS, C, 31),
        (VK_SUBTRACT, C, 31), (VK_DELETE, 0, 16), (VK_DELETE, A, 16),
        (VK_W, C, 60), (VK_W, C | S, 61), (VK_T, C | S, 7), (VK_NEXT, C, 70), (VK_PRIOR, C, 71), (VK_TAB, C, 72), (VK_TAB, C | S, 73),
        (VK_NEXT, C | S, 76), (VK_PRIOR, C | S, 77), (VK_NUMPAD1, C, 81), (VK_NUMPAD9, C, 89),
    ];
    for (vk, held, want) in table {
        assert_eq!(id(vk, held), Some(want), "key {:#04X} modifiers {held}", vk.0);
    }
    // Ctrl+Alt is AltGr and types characters; plain letters and Alt+F4 are left to Windows.
    for (vk, held) in [
        (VK_N, C | A), (VK_O, C | A), (VK_Z, C | A), (VK_C, C | A), (VK_V, C | A), (VK_A, C | A), (VK_OEM_PLUS, C | A),
        (VK_DELETE, C), (VK_R, C | S), (VK_BACK, 0), (VK_BACK, C), (VK_S, 0), (VK_S, S), (VK_S, A), (VK_F4, A), (VK_INSERT, 0), (VK_PROCESSKEY, C), (VK_RETURN, 0),
        (VK_F6, 0), (VK_F6, A | C), (VK_F6, A | S), (VK_W, 0), (VK_W, C | A), (VK_T, C), (VK_T, C | S | A), (VK_TAB, 0), (VK_TAB, S), (VK_1, C), (VK_NUMPAD1, 0), (VK_NEXT, 0), (VK_PRIOR, S),
    ] {
        assert_eq!(id(vk, held), None, "key {:#04X} modifiers {held}", vk.0);
    }
}

#[test]
fn page_keys_with_ctrl_are_left_for_tabs() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_NEXT, VK_PRIOR};
    for vk in [VK_PRIOR, VK_NEXT] {
        for shift in [false, true] {
            assert!(editing_key(vk, true, shift).is_none());
            assert!(matches!(editing_key(vk, false, shift), Some(Cmd::Move(_, s)) if s == shift));
        }
    }
}

#[test]
fn scrolling_stays_an_editing_key() {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_DOWN, VK_UP};
    for (vk, by) in [(VK_UP, -1), (VK_DOWN, 1)] {
        assert!(matches!(editing_key(vk, true, false), Some(Cmd::Scroll(n)) if n == by));
        assert!(matches!(editing_key(vk, false, true), Some(Cmd::Move(_, true))));
    }
}

/// Reads back one popup menu: each entry's number and text, a separator being (0, "").
fn entries(m: HMENU) -> Vec<(u32, String)> {
    (0..unsafe { GetMenuItemCount(Some(m)) })
        .map(|i| {
            let mut b = [0u16; 128];
            let n = unsafe { GetMenuStringW(m, i as u32, Some(&mut b), MF_BYPOSITION) } as usize;
            (unsafe { GetMenuItemID(m, i) }, String::from_utf16_lossy(&b[..n]))
        })
        .collect()
}

#[test]
fn the_menu_is_as_before_and_every_item_is_a_command() {
    let owner = menus().unwrap();
    let bar = owner.raw();
    let got: Vec<(String, Vec<(u32, String)>)> = entries(bar).into_iter().enumerate().map(|(i, (_, title))| (title, entries(unsafe { GetSubMenu(bar, i as i32) }))).collect();
    // A menu within a menu has no number; its own entries are commands.
    let children: Vec<_> = (0..unsafe { GetMenuItemCount(Some(bar)) })
        .flat_map(|i| {
            let m = unsafe { GetSubMenu(bar, i) };
            (0..unsafe { GetMenuItemCount(Some(m)) }).map(move |k| unsafe { GetSubMenu(m, k) })
        })
        .filter(|m| !m.is_invalid())
        .map(entries)
        .collect();
    assert_eq!(children.len(), 3);
    let recent = &children[0];
    let names = Enc::EXTRA.map(Enc::name);
    for (sub, kind) in children[1..].iter().zip(["read", "convert"]) {
        assert_eq!(sub.iter().map(|e| e.1.as_str()).collect::<Vec<_>>(), names);
        for ((id, _), enc) in sub.iter().zip(Enc::EXTRA) {
            let c = by_id(*id as usize).unwrap();
            assert_eq!(c.name, format!("encoding.{kind}_{}", enc.key()));
            assert!(c.group == if kind == "read" { Group::ReadExtra } else { Group::ConvertExtra });
        }
    }
    assert_eq!(recent.iter().map(|e| e.1.as_str()).collect::<Vec<_>>(), ["全部開啟", "清除最近開啟與復原紀錄（含未存檔內容）", "停用最近開啟清單"]);
    for (id, text) in got.iter().flat_map(|m| &m.1).chain(children.iter().flatten()).filter(|e| {
        !e.1.is_empty() && !matches!(e.1.as_str(), RECENT_MENU | READ_MORE | CONVERT_MORE)
    }) {
        let c = by_id(*id as usize).expect(text);
        assert!(*text == label(c) && c.group != Group::Keys);
    }
    let (cp, sys) = ansi();
    let actual = sys.map_or_else(|| format!("{cp}，未支援"), |e| e.name().to_string());
    let read = format!("用 ANSI（{actual}） 重新解讀");
    let write = format!("轉換成 ANSI（{actual}）");
    let line = "";
    let mut want: Vec<(&str, Vec<&str>)> = vec![
        ("檔案(&F)", vec!["開新檔案\tCtrl+N", "開啟…\tCtrl+O", "重新載入\tCtrl+R", line, "儲存\tCtrl+S", "另存新檔…\tCtrl+Alt+S", "全部儲存\tCtrl+Shift+S", "另存複本…", "重新命名…", line, "在新視窗開啟\tAlt+F6", "移到新視窗", line, "關閉\tCtrl+W", "全部關閉\tCtrl+Shift+W", "關閉其他頁籤", "關閉左側頁籤", "關閉右側頁籤", "關閉未變更的頁籤", "關閉釘選以外的頁籤", line, "復原關閉的頁籤\tCtrl+Shift+T", "最近開啟", line, "載入工作階段…", "儲存工作階段…", line, "在本機備份未儲存的修改", line, "結束\tAlt+F4"]),
        ("編輯(&E)", vec!["復原\tCtrl+Z", "重做\tCtrl+Y", line, "剪下\tCtrl+X", "複製\tCtrl+C", "貼上\tCtrl+V", line, "全選\tCtrl+A", line, "目前文件唯讀", "全部文件唯讀", "取消全部文件唯讀", "Windows 唯讀屬性…"]),
        ("搜尋(&S)", vec!["尋找…\tCtrl+F", "下一筆\tF3", "上一筆\tShift+F3", line, "跳到行號…\tCtrl+G"]),
        ("檢視(&V)", vec!["放大\tCtrl+滾輪", "縮小"]),
        ("編碼(&N)", vec![
            "用 UTF-8（自動辨識 BOM） 重新解讀", "用 Big5 重新解讀", "用 GB18030（含 GB2312） 重新解讀", "用 UTF-16 LE 重新解讀", "用 UTF-16 BE 重新解讀",
            &read, READ_MORE, line,
            "轉換成 UTF-8（無 BOM）", "轉換成 UTF-8（有 BOM）", "轉換成 UTF-16 LE（有 BOM）", "轉換成 UTF-16 LE（無 BOM）",
            "轉換成 UTF-16 BE（有 BOM）", "轉換成 UTF-16 BE（無 BOM）", "轉換成 Big5", "轉換成 GB18030（含 GB2312）",
            &write, CONVERT_MORE, line, "換行轉成 Windows（CRLF）", "換行轉成 Unix（LF）", "換行轉成 Macintosh（CR）",
        ]),
        ("頁籤(&B)", vec![
            "下一個頁籤\tCtrl+PageDown", "上一個頁籤\tCtrl+PageUp", "切換到最近用過的頁籤\tCtrl+Tab", "反向切換\tCtrl+Shift+Tab", line,
            "第一個頁籤", "最後一個頁籤", line, "頁籤往後移\tCtrl+Shift+PageDown", "頁籤往前移\tCtrl+Shift+PageUp", "頁籤移到最前", "頁籤移到最後", line, "釘選頁籤", line,
            "標色 1（橘）", "標色 2（綠）", "標色 3（青）", "標色 4（紫）", "標色 5（桃紅）", "移除顏色", line, "多列顯示頁籤", "全部頁籤…", line, "複製完整路徑", "複製檔名", "複製資料夾路徑",
        ]),
    ];
    want.push(if cfg!(feature = "bench") { ("量測(&T)", vec!["執行速度量測…", line, "關於 FastEdit", "第三方授權"]) } else { ("說明(&H)", vec!["關於 FastEdit", "第三方授權"]) });
    let texts: Vec<(&str, Vec<&str>)> = got.iter().map(|(t, m)| (t.as_str(), m.iter().map(|e| e.1.as_str()).collect())).collect();
    assert_eq!(texts, want);
    drop(owner);
    assert!(!unsafe { IsMenu(bar) }.as_bool());
}

#[test]
fn menu_ticks_and_availability_survive_a_reentrant_refresh() {
    let popup = Menu::popup().unwrap();
    let raw = popup.raw();
    let id = by_name("tab.pin").unwrap().id as u32;
    append(raw, "tab.pin").unwrap();
    // SAFETY: this thread owns the popup and keeps it alive throughout.
    unsafe {
        CheckMenuItem(raw, id, (MF_BYCOMMAND | MF_CHECKED).0);
        let _ = EnableMenuItem(raw, id, MF_BYCOMMAND | MF_GRAYED);
        let state = GetMenuState(raw, id, MF_BYCOMMAND);
        assert_ne!(state, u32::MAX);
        assert_ne!(state & MF_CHECKED.0, 0);
        assert_ne!(state & MF_GRAYED.0, 0);
        assert!(with(|_| ()).is_none());
        about_to_show(raw);
        assert_eq!(state, GetMenuState(raw, id, MF_BYCOMMAND));
    }
}

#[test]
fn an_unavailable_code_page_is_explicit_for_reading_and_writing() {
    for name in ["encoding.read_ansi", "encoding.convert_ansi"] {
        let c = by_name(name).unwrap();
        assert!(ansi_label(c, 99999, None).contains("99999，未支援"));
        assert!(ansi_label(c, 65001, Some(Enc::Utf8)).contains("UTF-8"));
    }
}

#[test]
fn about_shows_the_version_and_the_licence() {
    let t = about_text();
    assert!(t.contains(env!("CARGO_PKG_VERSION")) && t.contains("MIT License") && t.contains("WITHOUT WARRANTY"));
    assert!(NOTICES.1.starts_with("FastEdit 第三方授權") && NOTICES.1.contains("## 授權全文"));
}

#[test]
fn a_failed_attachment_releases_only_the_unattached_popup() {
    let child = recent_menu().unwrap();
    let popup = child.raw();
    let invalid = Menu(HMENU::default());
    assert!(invalid.attach("recent", child).is_err());
    assert!(!unsafe { IsMenu(popup) }.as_bool());

    let outer = Menu::popup().unwrap();
    let child = recent_menu().unwrap();
    let popup = child.raw();
    outer.attach("recent", child).unwrap();
    assert_eq!(unsafe { GetSubMenu(outer.raw(), 0) }, popup);
    drop(outer);
    assert!(!unsafe { IsMenu(popup) }.as_bool());
}

#[test]
fn a_window_owns_its_menu_tree_only_after_successful_creation() {
    use windows::core::w;
    for succeeds in [false, true] {
        let menu = menus().unwrap();
        let bar = menu.raw();
        let first = unsafe { GetSubMenu(bar, 0) };
        assert!(unsafe { IsMenu(first) }.as_bool());
        let class = if succeeds { w!("STATIC") } else { w!("FastEditNoSuchWindowClass37") };
        // SAFETY: a hidden, top-level test window created and destroyed on this thread.
        let created = menu.into_window(|| unsafe {
            let result = CreateWindowExW(WINDOW_EX_STYLE(0), class, None, WS_OVERLAPPEDWINDOW, 0, 0, 200, 120, None, None, None, None);
            if let Ok(h) = result.as_ref() {
                assert!(GetMenu(*h).is_invalid());
            }
            assert!(IsMenu(bar).as_bool());
            result
        });
        if succeeds {
            let h = created.unwrap();
            let attached = unsafe { GetMenu(h) };
            unsafe { DestroyWindow(h) }.unwrap();
            assert_eq!(attached, bar);
        } else {
            assert!(created.is_err());
        }
        assert!(!unsafe { IsMenu(bar) }.as_bool());
        assert!(!unsafe { IsMenu(first) }.as_bool());
    }
}
