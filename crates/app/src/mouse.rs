//! The pointer and wheel over the row of tabs, and its menu.
use crate::commands;
use crate::tabs::Hit;
use crate::window::{act, finish_composition, invalidate, with};
use fastedit_core::tabs::Shift;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, POINT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, ScreenToClient};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const TIP_TIMER: usize = 3;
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
pub fn moved(h: HWND, l: LPARAM) {
    let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
    let _ = unsafe { TrackMouseEvent(&mut t) };
    hover(h, Some(point(l)));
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
    let Some(on) = hit(point(l)) else {
        // Pressed somewhere else: nothing on the tabs is held any more.
        lost();
        return false;
    };
    hide_tip(h);
    finish_composition(h);
    unsafe {
        let _ = SetFocus(Some(h));
        SetCapture(h);
    }
    act(h, |a| {
        a.strip.pressed.down(Some(on));
        a.strip.hover = Some(on);
        match on {
            Hit::Tab(t) => a.activate(t),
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
/// The pointer was taken away while a button was held.
pub fn lost() {
    with(|a| {
        a.strip.pressed.lost();
        a.strip.middle.lost();
    });
}
pub fn up(h: HWND, l: LPARAM, done: Option<Hit>) {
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
    let on = hit(point(l)).and_then(Hit::tab);
    with(|a| a.strip.middle.down(on));
    if on.is_some() {
        hide_tip(h);
        finish_composition(h);
    }
}
pub fn middle_up(h: HWND, l: LPARAM) {
    let on = hit(point(l)).and_then(Hit::tab);
    act(h, |a| {
        if let Some(t) = a.strip.middle.up(on) {
            a.middle_close(t);
        }
    });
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
    finish_composition(h);
    let back = steps > 0;
    act(h, |a| match (keys & CONTROL != 0, keys & SHIFT != 0) {
        (true, true) => a.activate_end(!back),
        (true, false) => a.step(back),
        (false, true) => a.move_tab(if back { Shift::Prev } else { Shift::Next }),
        (false, false) => a.strip.scroll(-steps as i64),
    });
    hover(h, Some(p));
    true
}

/// The menu of a tab: at the pointer, or by keyboard under the tab on screen.
pub fn context_menu(h: HWND, l: LPARAM) -> bool {
    let (at, on) = if l.0 == -1 {
        let Some(on) = with(|a| a.id()) else { return false };
        let Some((x, y)) = with(|a| {
            let (x, y, _) = a.strip.rect_of(a.id())?;
            let px = |v: f32| (v * a.dpi / 96.0) as i32;
            Some((px(x), px(y + crate::tabs::ROW)))
        })
        .flatten() else {
            return false;
        };
        let mut p = POINT { x, y };
        let _ = unsafe { ClientToScreen(h, &mut p) };
        ((p.x, p.y), on)
    } else {
        let at = point(l);
        let Some(tab) = hit(inside(h, at)).and_then(Hit::tab) else { return false };
        finish_composition(h);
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

const MENU: [&str; 10] =
    ["file.close", "file.close_others", "file.close_left", "file.close_right", "file.close_unchanged", "", "file.reload", "", "file.save", "file.save_as"];

fn choose(h: HWND, (x, y): (i32, i32)) -> Option<&'static str> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for name in MENU {
            match commands::by_name(name) {
                Some(c) => {
                    let off = if with(|a| (c.enabled)(a)) == Some(true) { MENU_ITEM_FLAGS(0) } else { MF_GRAYED };
                    let text = crate::files::wide(commands::label(c));
                    let _ = AppendMenuW(menu, MF_STRING | off, c.id as usize, PCWSTR(text.as_ptr()));
                }
                None => {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                }
            }
        }
        let id = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON, x, y, None, h, None).0;
        let _ = DestroyMenu(menu);
        commands::by_id(id as usize).map(|c| c.name)
    }
}
