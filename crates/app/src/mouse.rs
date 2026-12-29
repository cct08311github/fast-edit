//! The pointer and wheel over the row of tabs, and its menu.
use crate::commands;
use crate::tabs::Hit;
use crate::window::{act, finish_composition, invalidate, with};
use fastedit_core::tabs::Shift;
use std::cell::Cell;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TIP_TIMER: usize = 3;
/// Runs while a dragged tab is held at an edge of the tabs.
pub const DRAG_TIMER: usize = 5;
/// The numbers of the list of all tabs start here: above any command's, which is 16 bits.
const LIST_ID: usize = 1 << 16;
const DRAG_EVERY_MS: u32 = 120;
/// The left button, in the mouse messages.
const LEFT: usize = 1;
/// The pointer rests this long before the path is shown.
const TIP_AFTER_MS: u32 = 500;
/// Held keys in the mouse messages.
const SHIFT: usize = 4;
const CONTROL: usize = 8;

pub fn point(l: LPARAM) -> (i32, i32) {
    (l.0 as i16 as i32, (l.0 >> 16) as i16 as i32)
}
/// What of the row of tabs is at a point given in pixels of the window's inside.
fn hit((x, y): (i32, i32)) -> Option<Hit> {
    with(|a| a.strip.hit(x as f32 * 96.0 / a.dpi, y as f32 * 96.0 / a.dpi)).flatten()
}
fn inside(h: HWND, screen: (i32, i32)) -> (i32, i32) {
    let mut p = POINT { x: screen.0, y: screen.1 };
    let _ = unsafe { ScreenToClient(h, &mut p) };
    (p.x, p.y)
}

pub fn hide_tip(h: HWND) {
    let _ = unsafe { KillTimer(Some(h), TIP_TIMER) };
    if with(|a| a.strip.tip_for.take()).flatten().is_some() {
        invalidate(h);
    }
}

/// The pointer is at `p`, or has left the window.
fn hover(h: HWND, p: Option<(i32, i32)>) {
    let now = p.and_then(hit);
    let Some(was) = with(|a| std::mem::replace(&mut a.strip.hover, now)) else { return };
    if was == now {
        return;
    }
    invalidate(h);
    if was.and_then(Hit::tab) != now.and_then(Hit::tab) {
        hide_tip(h);
        if now.and_then(Hit::tab).is_some() {
            unsafe { SetTimer(Some(h), TIP_TIMER, TIP_AFTER_MS, None) };
        }
    }
}
pub fn moved(h: HWND, keys: usize, l: LPARAM) {
    if drag_to(h, keys, point(l)) {
        return;
    }
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
    let _ = unsafe { TrackMouseEvent(&mut t) };
    hover(h, Some(point(l)));
}
thread_local!(static SCROLLING: Cell<bool> = const { Cell::new(false) });
/// Starts or stops the timer that scrolls under a drag. It is not restarted while it
/// runs, or a moving pointer would never let it ring.
fn scroll_while(h: HWND, on: bool) {
    SCROLLING.with(|running| crate::window::track_timer(running, on,
        || unsafe { SetTimer(Some(h), DRAG_TIMER, DRAG_EVERY_MS, None) != 0 },
        || { let _ = unsafe { KillTimer(Some(h), DRAG_TIMER) }; },
    ));
}
/// Moves a drag along. False if no tab is being dragged.
fn drag_to(h: HWND, keys: usize, p: (i32, i32)) -> bool {
    // The button was let go, or the pointer taken away, without this window being told.
    if keys & LEFT == 0 || unsafe { GetCapture() } != h {
        cancel_drag(h);
        return false;
    }
    let slack = unsafe { (GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG)) };
    let Some((dragging, target, edge)) = with(|a| {
        let dragging = a.strip.drag.motion(p, slack);
        a.lay_strip();
        (dragging, a.strip.has_drop(), a.strip.edge)
    }) else {
        return false;
    };
    if !dragging {
        return false;
    }
    hide_tip(h);
    with(|a| a.strip.hover = None);
    scroll_while(h, edge != 0);
    // No cursor messages come while the pointer is captured.
    unsafe { SetCursor(LoadCursorW(None, if target { IDC_ARROW } else { IDC_NO }).ok()) };
    invalidate(h);
    true
}
/// The timer of a drag held at an edge.
pub fn drag_due(h: HWND) {
    let edge = with(|a| {
        let edge = a.strip.edge;
        a.strip.scroll(edge);
        a.lay_strip();
        edge
    });
    if edge.unwrap_or(0) == 0 {
        scroll_while(h, false);
    }
    invalidate(h);
}
/// Gives a drag up and lets go of the pointer; the tabs stay as they were. True if a
/// tab was being dragged.
pub fn cancel_drag(h: HWND) -> bool {
    let dragged = with(|a| a.strip.cancel_drag()) == Some(true);
    scroll_while(h, false);
    if dragged {
        release(h);
        invalidate(h);
    }
    dragged
}
/// What the button was let go of, and the drop of a drag. Like `let_go`, to be called
/// before the capture is released.
pub fn take_drop(h: HWND, l: LPARAM) -> Option<(u64, usize)> {
    scroll_while(h, false);
    let dropped = with(|a| {
        let p = point(l);
        a.strip.drag.motion(p, (i32::MAX, i32::MAX));
        a.lay_strip();
        a.strip.take_drop()
    })
    .flatten();
    invalidate(h);
    dropped
}

pub fn left(h: HWND) {
    hover(h, None);
}
pub fn tip_due(h: HWND) {
    let _ = unsafe { KillTimer(Some(h), TIP_TIMER) };
    with(|a| a.strip.tip_for = a.strip.hover.and_then(Hit::tab));
    invalidate(h);
}

/// True if the press was on the row of tabs.
pub fn down(h: HWND, l: LPARAM, double: bool) -> bool {
    if with(|a| a.strip.middle.held().is_some()) == Some(true) {
        abandon(h);
    }
    let Some(on) = hit(point(l)) else {
        // Pressed somewhere else: nothing on the tabs is held any more.
        abandon(h);
        return false;
    };
    hide_tip(h);
    if !finish_composition(h) {
        abandon(h);
        return true;
    }
    if on == Hit::List {
        abandon(h);
        list_tabs(h);
        return true;
    }
    unsafe {
        let _ = SetFocus(Some(h));
        SetCapture(h);
        if GetCapture() != h {
            lost(h);
            return true;
        }
    }
    let p = point(l);
    act(h, |a| {
        a.strip.pressed.down(Some(on));
        a.strip.hover = Some(on);
        a.strip.cancel_drag();
        // A selection whose end was never heard of must not follow this press.
        a.selecting = None;
        match on {
            Hit::Tab(t) => {
                a.activate(t);
                a.strip.drag.press(t, p);
            }
            Hit::Blank if double => a.new_tab(),
            _ => {}
        }
    });
    true
}
/// Takes what the button was let go on. To be called before the capture is released, as
/// releasing it counts as losing the hold.
pub fn let_go(l: LPARAM) -> Option<Hit> {
    let on = hit(point(l));
    with(|a| a.strip.pressed.up(on)).flatten()
}
/// ReleaseCapture applies to the thread, not a specific window.
pub fn release(h: HWND) {
    if unsafe { GetCapture() } == h {
        let _ = unsafe { ReleaseCapture() };
    }
}
pub fn abandon(h: HWND) {
    lost(h);
    release(h);
}
thread_local!(static LOST: Cell<bool> = const { Cell::new(false) });

/// Capture can be transferred inside a native call while App is borrowed.
pub fn lost(h: HWND) {
    scroll_while(h, false);
    LOST.set(true);
    finish_loss(h);
}

pub fn finish_loss(h: HWND) {
    if !LOST.get() {
        return;
    }
    let Some(dragged) = with(|a| {
        LOST.set(false);
        a.selecting = None;
        a.strip.pressed.lost();
        a.strip.middle.lost();
        a.strip.cancel_drag()
    }) else { return };
    if dragged {
        invalidate(h);
    }
}
pub fn up(h: HWND, l: LPARAM, done: Option<Hit>, drop: Option<(u64, usize)>) {
    if let Some((tab, gap)) = drop {
        act(h, |a| a.drop_tab(tab, gap));
        return rest(h, point(l));
    }
    let Some(done) = done else { return };
    act(h, |a| {
        if let Hit::Close(t) = done {
            a.press_close(t);
        }
    });
    rest(h, point(l));
}
/// The tabs may have moved under a pointer that stayed still.
fn rest(h: HWND, p: (i32, i32)) {
    with(|a| a.lay_strip());
    hover(h, Some(p));
}
pub fn middle_down(h: HWND, l: LPARAM) {
    let Some(tab) = hit(point(l)).and_then(Hit::tab) else { return };
    hide_tip(h);
    if !finish_composition(h) || !unsafe { GetCapture() }.is_invalid() {
        return;
    }
    // Only arm the close after acquiring the release, even outside the window.
    unsafe { SetCapture(h) };
    if unsafe { GetCapture() } == h && with(|a| a.strip.middle.down(Some(tab))).is_none() {
        release(h);
    }
}
pub fn middle_up(h: HWND, l: LPARAM) {
    let on = hit(point(l)).and_then(Hit::tab);
    let Some((true, done)) = with(|a| (a.strip.middle.held().is_some(), a.strip.middle.up(on))) else { return };
    if unsafe { GetCapture() } != h {
        return;
    }
    // Releasing synchronously sends WM_CAPTURECHANGED. Take the result
    // first and give up the capture before a close prompt can open.
    release(h);
    if let Some(t) = done {
        act(h, |a| a.middle_close(t));
    }
    rest(h, point(l));
}

/// True if the wheel turned over the row of tabs: Ctrl switches, Shift moves the tab,
/// both go to an end, and neither scrolls the rows.
pub fn wheel(h: HWND, keys: usize, turned: i16, l: LPARAM) -> bool {
    let p = inside(h, point(l));
    if hit(p).is_none() {
        return false;
    }
    let Some(steps) = with(|a| {
        // Fine-grained wheels and touchpads send parts of a step.
        let total = a.strip.wheel + turned as i32;
        a.strip.wheel = total % 120;
        total / 120
    }) else {
        return true;
    };
    if steps == 0 {
        return true;
    }
    hide_tip(h);
    if !finish_composition(h) {
        return true;
    }
    if keys & (CONTROL | SHIFT) != 0 {
        cancel_drag(h);
    }
    let back = steps > 0;
    act(h, |a| match (keys & CONTROL != 0, keys & SHIFT != 0) {
        (true, true) => a.activate_end(!back),
        (true, false) => a.step(back),
        (false, true) => a.move_tab(if back { Shift::Prev } else { Shift::Next }),
        (false, false) => a.strip.scroll(-steps as i64),
    });
    // Under a drag the rows may scroll; the drop follows and nothing is hovered.
    if with(|a| {
        a.lay_strip();
        a.strip.drag.dragging().is_some()
    }) != Some(true)
    {
        hover(h, Some(p));
    }
    true
}

/// Where a point given in DIPs of the window's inside is on the screen.
fn on_screen(h: HWND, (x, y): (f32, f32), dpi: f32) -> (i32, i32) {
    let px = |v: f32| (v * dpi / 96.0) as i32;
    let mut p = POINT { x: px(x), y: px(y) };
    let _ = unsafe { ClientToScreen(h, &mut p) };
    (p.x, p.y)
}

/// The list of all tabs as a menu, the one on screen ticked.
fn list_menu(tabs: &[(u64, String, bool)]) -> Option<commands::Menu> {
    let menu = commands::Menu::popup().ok()?;
    for (i, (_, text, shown)) in tabs.iter().enumerate() {
        let text = crate::files::wide(text);
        let tick = if *shown { MF_CHECKED } else { MF_UNCHECKED };
        unsafe { AppendMenuW(menu.raw(), MF_STRING | tick, LIST_ID + i, PCWSTR(text.as_ptr())) }.ok()?;
    }
    Some(menu)
}
/// The tab an entry of that menu stands for.
fn listed(id: usize, tabs: &[(u64, String, bool)]) -> Option<u64> {
    id.checked_sub(LIST_ID).and_then(|i| tabs.get(i)).map(|t| t.0)
}

/// Offers every tab by name, below the row of tabs.
pub fn list_tabs(h: HWND) {
    if !finish_composition(h) {
        return;
    }
    hide_tip(h);
    let Some((tabs, at, dpi)) = with(|a| {
        let x = if a.strip.single { (a.size.0 as f32 * 96.0 / a.dpi - crate::tabs::LIST).max(0.0) } else { 0.0 };
        (a.tab_list(), (x, a.strip.height()), a.dpi)
    }) else {
        return;
    };
    let (x, y) = on_screen(h, at, dpi);
    let Some(menu) = list_menu(&tabs) else { return };
    let id = unsafe { TrackPopupMenu(menu.raw(), TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, h, None) }.0;
    drop(menu);
    let chosen = listed(id as usize, &tabs);
    if let Some(tab) = chosen {
        act(h, |a| a.activate(tab));
    }
}

/// The menu of a tab: at the pointer, or by keyboard under the tab on screen.
pub fn context_menu(h: HWND, l: LPARAM) -> bool {
    let (at, on) = if l.0 == -1 {
        if !finish_composition(h) {
            return true;
        }
        let Some(on) = with(|a| a.id()) else { return false };
        let Some((at, dpi)) = with(|a| {
            // The tab may have been scrolled out of sight; the menu belongs under it.
            a.strip.reveal_again();
            a.lay_strip();
            let (x, y, _) = a.strip.rect_of(a.id())?;
            Some(((x.max(0.0), y + crate::tabs::ROW), a.dpi))
        })
        .flatten() else {
            return false;
        };
        (on_screen(h, at, dpi), on)
    } else {
        let at = point(l);
        let Some(tab) = hit(inside(h, at)).and_then(Hit::tab) else { return false };
        if !finish_composition(h) {
            return true;
        }
        act(h, |a| a.activate(tab));
        (at, tab)
    };
    hide_tip(h);
    let _ = unsafe { ReleaseCapture() };
    if let Some(c) = choose(h, at).and_then(commands::by_name) {
        commands::invoke_on(h, c, Some(on));
    }
    true
}

/// Stands for the menu of recent files.
const RECENT: &str = "@recent";
/// The menu of a tab. "" is a line; an entry starting with `>` opens a menu of the
/// names that follow its title, separated by spaces.
const MENU: [&str; 25] = [
    "file.close",
    "file.close_others",
    "file.close_left",
    "file.close_right",
    "file.close_unchanged",
    "file.close_unpinned",
    "file.reopen",
    "",
    "tab.pin",
    ">標色 tab.color_1 tab.color_2 tab.color_3 tab.color_4 tab.color_5 - tab.color_none",
    ">移動頁籤 tab.move_first tab.move_prev tab.move_next tab.move_last",
    "tab.multi_row",
    "tab.list",
    RECENT,
    "",
    "copy.path",
    "copy.name",
    "copy.folder",
    "",
    "file.reload",
    "",
    "file.save",
    "file.save_as",
    "",
    "file.close_all",
];

/// The menu of a tab, ready to show.
fn tab_menu() -> Option<commands::Menu> {
    let menu = commands::Menu::popup().ok()?;
    for entry in MENU {
        let sub = match entry.strip_prefix('>').and_then(|e| e.split_once(' ')) {
            Some((title, names)) => Some((title, commands::submenu(names.split(' ')))),
            None => (entry == RECENT).then(|| (commands::RECENT_MENU, commands::recent_menu())),
        };
        match sub {
            Some((title, inner)) => menu.attach(title, inner.ok()?).ok()?,
            None => commands::append(menu.raw(), entry).ok()?,
        }
    }
    Some(menu)
}

fn choose(h: HWND, (x, y): (i32, i32)) -> Option<&'static str> {
    let menu = tab_menu()?;
    let id = unsafe { TrackPopupMenu(menu.raw(), TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, h, None) }.0;
    commands::by_id(id as usize).map(|c| c.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_drag_timer_is_retried_without_restarting_a_running_one() {
        let running = Cell::new(false);
        let attempts = Cell::new(0);
        let stopped = Cell::new(0);
        let change = |on| crate::window::track_timer(&running, on, || {
            attempts.set(attempts.get() + 1);
            attempts.get() == 2
        }, || stopped.set(stopped.get() + 1));
        change(true);
        assert!(!running.get());
        change(true);
        change(true);
        assert!(running.get());
        assert_eq!(attempts.get(), 2);
        change(false);
        change(false);
        assert!(!running.get());
        assert_eq!(stopped.get(), 1);
    }

    #[test]
    fn every_entry_of_the_tab_menu_is_a_command() {
        for entry in MENU {
            let names = match entry.strip_prefix('>') {
                Some(sub) => sub.split_once(' ').expect("a title and names").1,
                None => entry,
            };
            for name in names.split(' ').filter(|n| !matches!(*n, "" | "-" | RECENT)) {
                assert!(commands::by_name(name).is_some(), "{name}");
            }
        }
        assert!(MENU.contains(&RECENT));
        let owner = tab_menu().expect("a menu");
        let menu = owner.raw();
        assert_eq!(unsafe { GetMenuItemCount(Some(menu)) }, MENU.len() as i32);
        drop(owner);
        assert!(!unsafe { IsMenu(menu) }.as_bool());
    }

    #[test]
    fn the_list_of_200_tabs_is_its_own() {
        let tabs: Vec<(u64, String, bool)> = (0..200).map(|i| (1000 + i, format!("{i}.txt"), i == 130)).collect();
        let owner = list_menu(&tabs).expect("a menu");
        let menu = owner.raw();
        // What Windows asks before showing it must leave it as it is.
        commands::about_to_show(menu);
        assert_eq!(unsafe { GetMenuItemCount(Some(menu)) }, 200);
        for (i, t) in tabs.iter().enumerate() {
            let id = unsafe { GetMenuItemID(menu, i as i32) };
            assert_eq!(listed(id as usize, &tabs), Some(t.0));
            let state = unsafe { GetMenuState(menu, i as u32, MF_BYPOSITION) };
            assert_eq!(state & MF_CHECKED.0 != 0, t.2, "{i}");
            let mut text = [0u16; 32];
            let n = unsafe { GetMenuStringW(menu, i as u32, Some(&mut text), MF_BYPOSITION) } as usize;
            assert_eq!(String::from_utf16_lossy(&text[..n]), t.1);
        }
        drop(owner);
        assert!(!unsafe { IsMenu(menu) }.as_bool());
    }

    #[test]
    fn the_numbers_of_the_list_are_no_commands() {
        // The recent files are commands of their own, unlike all others (their names and
        // numbers are checked with the table).
        assert!(commands::COMMANDS.iter().all(|c| (c.id as usize) < LIST_ID));
        assert_eq!(commands::COMMANDS.iter().filter(|c| c.group == commands::Group::Keys && c.name.starts_with("recent.")).count(), fastedit_core::shelf::RECENT);
        assert_eq!(listed(0, &[(1, String::new(), false)]), None);
    }
}
