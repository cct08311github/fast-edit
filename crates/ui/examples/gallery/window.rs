//! The widgets in a window, to try them: buttons with Tab, a command bar (Ctrl+Shift+P), a
//! text field where typing `@` opens a mention list, a list whose selected note the
//! delete button removes, both scrollbars, tooltips and messages, and a text area that
//! takes input methods. Tab goes round everything, also out of the edit control; Ctrl+Z
//! takes back a deletion, Escape closes the message.
use crate::scene::{commands, notes, people, Sample};
use crate::typing::Typing;
use fast_ui::d2d::{notification_time, system_theme, wheel_step, EditStyle, Renderer};
use fast_ui::icons::Icon;
use fast_ui::ime::Ime;
use fast_ui::input::{Event, Key};
use fast_ui::paint::{Font, Painter, Rect, Text};
use fast_ui::theme::{Theme, CONTROL, DARK, LIGHT};
use fast_ui::widgets::*;
use std::cell::RefCell;
use std::time::Instant;
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ScreenToClient, ValidateRect, HDC};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Indices of the toolbar buttons.
const PALETTE: usize = 0;
const THEME: usize = 1;
const DELETE: usize = 2;
const TIMER: usize = 1;

struct App {
    hwnd: HWND,
    renderer: Renderer,
    d2d: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    theme: Theme,
    dark: bool,
    scale: f32,
    style: EditStyle,
    /// The field one can type `@` in, its edit control and the command bar's.
    field: Field,
    note: HWND,
    query: HWND,
    toolbar: Vec<Button>,
    focus: Option<usize>,
    card: Card,
    toast: Toast,
    tip: Tooltip,
    palette: CommandList,
    palette_open: bool,
    mention: CommandList,
    mention_open: bool,
    bars: [Scrollbar; 2],
    list: List,
    notes: Sample,
    /// What was deleted last, and where it was.
    deleted: Option<(usize, (u64, Row, bool))>,
    all: Sample,
    found: Sample,
    /// A click closed a list: what is left of the same clicks is for nothing else.
    closed_by_click: bool,
    typing: Typing,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    /// Outside `APP`, so that messages sent during a call of the app find it free.
    static IME: Ime = const { Ime::new() };
}

/// Runs `f` unless the app is already busy, which it is when a call it made sends the
/// window a message at once.
fn with<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|a| a.try_borrow_mut().ok()?.as_mut().map(f))
}

/// Changes the app and draws what came of it.
fn update(f: impl FnOnce(&mut App)) {
    with(|app| {
        f(app);
        app.refresh();
    });
}

fn text_of(edit: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: the length goes with the buffer.
    let n = unsafe { GetWindowTextW(edit, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn filtered(all: &Sample, typed: &str) -> Sample {
    let rows = all.0.iter().filter(|r| r.1.text.contains(typed)).map(|r| {
        let mut r = r.clone();
        let at = r.1.text.find(typed).filter(|_| !typed.is_empty());
        r.1.matched = at.map(|at| at..at + typed.len()).into_iter().collect();
        r
    });
    Sample(rows.collect())
}

impl App {
    fn size(&self) -> Rect {
        let mut r = RECT::default();
        // SAFETY: `r` outlives the call.
        let _ = unsafe { GetClientRect(self.hwnd, &mut r) };
        Rect::new(0.0, 0.0, r.right as f32 / self.scale, r.bottom as f32 / self.scale)
    }

    fn show(&self, edit: HWND, r: Rect) {
        let px = |v: f32| (v * self.scale).round() as i32;
        let flags = SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW;
        // SAFETY: a window of this thread.
        let _ = unsafe { SetWindowPos(edit, None, px(r.x), px(r.y), px(r.w), px(r.h), flags) };
    }

    fn layout(&mut self) {
        let bounds = self.size();
        let mut x = 24.0;
        for b in &mut self.toolbar {
            let w = b.width(&self.renderer);
            b.rect = Rect::new(x, 24.0, w, CONTROL);
            x += w + 8.0;
        }
        self.field.place(24.0, 72.0, 420.0, &self.renderer);
        self.card.place(24.0, 176.0, 460.0, &self.renderer);
        self.list.set_rect(Rect::new(520.0, 320.0, 240.0, 3.0 * self.list.row_height()));
        self.toast.place(bounds, &self.renderer);
        self.typing.rect = Rect::new(24.0, 376.0, 460.0, CONTROL);
        let (bx, by) = (520.0, 128.0);
        self.bars[0].rect = Rect::new(bx + 228.0, by, Scrollbar::WIDTH, 160.0);
        self.bars[1].rect = Rect::new(bx, by + 160.0, 228.0, Scrollbar::WIDTH);
        if self.field.editing() {
            self.show(self.note, self.field.edit_rect());
        } else {
            // SAFETY: a window of this thread.
            let _ = unsafe { ShowWindow(self.note, SW_HIDE) };
        }
        if self.palette_open {
            let height = self.palette.height(self.found.0.len(), 8);
            self.palette.set_rect(place_center(bounds, 560.0, height));
            if let Some(r) = self.palette.edit_rect() {
                self.show(self.query, r);
            }
        }
        if self.mention_open {
            let mut at = POINT::default();
            // SAFETY: `at` outlives the call. The caret is the focused note's.
            let _ = unsafe { GetCaretPos(&mut at) };
            let edit = self.field.edit_rect();
            let caret = Rect::new(edit.x + at.x as f32 / self.scale, edit.y, 1.0, edit.h);
            let height = self.mention.height(self.mention_results().0.len(), 8);
            self.mention.set_rect(place_at_caret(caret, bounds, 260.0, height));
        }
    }

    fn mention_results(&self) -> Sample {
        let text = text_of(self.note);
        filtered(&people(), text.rsplit_once('@').map_or("", |t| t.1))
    }

    fn open_palette(&mut self) {
        (self.palette_open, self.mention_open, self.focus) = (true, false, None);
        self.palette.reset();
        self.found = filtered(&self.all, "");
        self.palette.update(&self.found);
        if let Some(i) = &mut self.palette.input {
            i.focused = true;
        }
        self.field.focused = false;
        // SAFETY: a window of this thread.
        let _ = unsafe { SetWindowTextW(self.query, w!("")) };
        self.layout();
        // SAFETY: as above.
        let _ = unsafe { SetFocus(Some(self.query)) };
    }

    fn close_lists(&mut self) {
        if self.palette_open {
            // SAFETY: windows of this thread.
            unsafe {
                let _ = ShowWindow(self.query, SW_HIDE);
                let _ = SetFocus(Some(self.hwnd));
            }
        }
        (self.palette_open, self.mention_open) = (false, false);
    }

    /// The text in one of the edit controls changed.
    fn typed(&mut self, edit: HWND) {
        if edit == self.query && self.palette_open {
            self.found = filtered(&self.all, &text_of(self.query));
            self.palette.update(&self.found);
        } else if edit == self.note {
            let text = text_of(self.note);
            self.field.error = text.contains('/').then(|| "不能含有「/」，請改用其他符號。".into());
            self.field.filled = !text.is_empty();
            let asking = text.rsplit_once('@').is_some_and(|t| !t.1.contains(' '));
            if asking && !self.mention_open {
                self.mention.reset();
            }
            self.mention_open = asking;
            if asking {
                let found = self.mention_results();
                self.mention.update(&found);
            }
        }
        self.layout();
    }

    fn done(&mut self, words: &str, undo: bool) {
        self.toast.show(words, undo.then_some("復原"), Instant::now());
        self.layout();
    }

    fn act(&mut self, button: usize) {
        match button {
            PALETTE => self.open_palette(),
            THEME => {
                self.dark = !self.dark;
                self.retheme();
            }
            DELETE => self.delete(),
            _ => self.done("已新增", false),
        }
    }

    fn delete(&mut self) {
        if let Some(i) = self.list.selected() {
            self.deleted = Some((i, self.notes.0.remove(i)));
            self.list.update(&self.notes);
            self.done("已移到資源回收筒", true);
        }
    }

    fn restore(&mut self) {
        if let Some((at, note)) = self.deleted.take() {
            self.notes.0.insert(at.min(self.notes.0.len()), note);
            self.list.update(&self.notes);
            self.list.select(at, &self.notes);
        }
        self.done("已復原", false);
    }

    fn listed(&mut self, action: Option<ListAction>) {
        match action {
            Some(ListAction::Activated(i, _)) => {
                let name = self.notes.0.get(i).map_or(String::new(), |r| r.1.text.clone());
                self.done(&format!("開啟「{name}」"), false);
            }
            Some(ListAction::EmptyAction) => {
                self.notes = notes();
                self.list.update(&self.notes);
            }
            Some(_) | None => {}
        }
    }

    /// Gives the note field the keyboard.
    fn edit_note(&mut self) {
        self.field.focused = true;
        self.layout();
        // SAFETY: a window of this thread.
        let _ = unsafe { SetFocus(Some(self.note)) };
    }

    fn retheme(&mut self) {
        self.theme = system_theme().unwrap_or(if self.dark { DARK } else { LIGHT });
        self.style = self.renderer.edit_style(&self.theme, self.scale, Font::Body);
        self.style.apply(self.note, "");
        self.style.apply(self.query, "輸入檔名或指令");
        let wheel = wheel_step();
        self.list.wheel = wheel;
        self.palette.set_wheel(wheel);
        self.mention.set_wheel(wheel);
        if let Some(time) = notification_time() {
            self.toast.set_stay(time, time.saturating_mul(2));
        }
    }

    fn picked(&mut self, palette: bool, index: usize) {
        if palette {
            let name = self.found.0.get(index).map_or(String::new(), |r| r.1.text.clone());
            self.close_lists();
            self.done(&format!("已執行「{name}」"), false);
        } else {
            let found = self.mention_results();
            let text = text_of(self.note);
            if let (Some(row), Some((before, _))) = (found.0.get(index), text.rsplit_once('@')) {
                let text: Vec<u16> = format!("{before}@{} ", row.1.text).encode_utf16().chain([0]).collect();
                self.mention_open = false;
                // SAFETY: the text is null-terminated; -1 puts the caret at its end.
                unsafe {
                    let _ = SetWindowTextW(self.note, PCWSTR(text.as_ptr()));
                    SendMessageW(self.note, 0x00B1, Some(WPARAM(text.len() - 1)), Some(LPARAM(-1)));
                }
                // The notice of the change finds the window busy here.
                self.typed(self.note);
            }
        }
    }

    /// Whether a point is on the open list, which takes no focus from the edit control.
    fn over_list(&self, x: f32, y: f32) -> bool {
        (self.palette_open && self.palette.rect().contains(x, y))
            || (self.mention_open && self.mention.rect().contains(x, y))
    }

    /// An event for whichever list is open; true if a list took it.
    fn forward_to_list(&mut self, event: &Event) -> bool {
        let (palette, action) = if self.palette_open {
            (true, self.palette.event(event, &self.found))
        } else if self.mention_open {
            let found = self.mention_results();
            (false, self.mention.event(event, &found))
        } else {
            return false;
        };
        match action {
            Some(CommandAction::Picked(i, _)) => self.picked(palette, i),
            Some(CommandAction::Dismissed) => self.close_lists(),
            Some(_) | None => {}
        }
        true
    }

    fn mouse(&mut self, event: Event) {
        let now = Instant::now();
        if self.closed_by_click {
            if matches!(event, Event::DoubleClick(..) | Event::Up(..)) {
                return;
            }
            self.closed_by_click = !matches!(event, Event::Down(..));
        }
        // The list is on top: what happens over it goes to nothing below.
        let list =
            if self.palette_open { Some(self.palette.rect()) } else { self.mention_open.then(|| self.mention.rect()) };
        if let Some(r) = list {
            self.forward_to_list(&event);
            if matches!(event, Event::Up(..)) && !self.palette_open && !self.mention_open {
                self.closed_by_click = true;
            }
            match event {
                Event::Down(x, y) if !r.contains(x, y) => self.close_lists(),
                _ => return,
            }
        }
        if self.toast.event(&event, now) {
            self.restore();
        }
        let action = self.list.event(&event, &self.notes);
        self.listed(action);
        match self.field.event(&event) {
            Some(FieldAction::Focus) => self.edit_note(),
            Some(FieldAction::Button) => self.clear_note(),
            Some(_) | None => {}
        }
        let mut clicked = None;
        for (i, b) in self.toolbar.iter_mut().enumerate() {
            if b.event(&event) {
                clicked = Some(i);
            }
        }
        match event {
            Event::Down(x, y) => {
                self.tip.hide();
                // What was clicked has the focus, without a ring.
                let n = self.toolbar.len();
                let toolbar = self.toolbar.iter().position(|b| b.rect.contains(x, y));
                let card = self.card.buttons.iter().position(|b| b.rect.contains(x, y));
                let at = if self.list.rect().contains(x, y) {
                    Some(n + 2 + self.card.buttons.len())
                } else if self.field.box_rect().contains(x, y) {
                    Some(n)
                } else {
                    toolbar.or(card.map(|i| n + 2 + i))
                };
                self.mark_focus(at, Focus::Pointer);
            }
            Event::Move(x, y) => {
                let over = self.toolbar.iter().find(|b| b.rect.contains(x, y));
                let note = over.map(|b| {
                    let words = match b.kind {
                        ButtonKind::Icon => b.label.as_str(),
                        _ => "可用滑鼠，也可用 Tab 與 Enter",
                    };
                    (b.rect, words)
                });
                self.tip.over(note, now);
            }
            Event::Leave => self.tip.over(None, now),
            _ => {}
        }
        for bar in &mut self.bars {
            bar.event(&event);
        }
        if let Some(i) = self.card.event(&event) {
            self.done(if i == 0 { "已重新載入" } else { "保留了目前的版本" }, false);
        }
        if let Some(i) = clicked {
            self.act(i);
        }
    }

    /// The stops of Tab in order: the toolbar, the note, its clear button, the card's
    /// buttons and the list.
    fn mark_focus(&mut self, at: Option<usize>, how: Focus) {
        self.focus = at;
        let n = self.toolbar.len();
        let of = |i: usize| if at == Some(i) { how } else { Focus::None };
        for (i, b) in self.toolbar.iter_mut().enumerate() {
            b.focus = of(i);
        }
        if let Some(b) = &mut self.field.button {
            b.focus = of(n + 1);
        }
        for (i, b) in self.card.buttons.iter_mut().enumerate() {
            b.focus = of(n + 2 + i);
        }
        self.list.focus = of(n + 2 + self.card.buttons.len());
    }

    fn key(&mut self, key: Key, shift: bool) {
        let n = self.toolbar.len();
        let list = n + 2 + self.card.buttons.len();
        if key == Key::Tab {
            let at = next_focus(self.focus, list + 1, shift, |_| true);
            self.mark_focus(at, Focus::Keyboard);
            if at == Some(n) {
                self.edit_note();
            } else {
                self.field.focused = false;
                // SAFETY: a window of this thread.
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
                self.layout();
            }
            return;
        }
        if key == Key::Escape {
            self.toast.hide();
        }
        let Some(at) = self.focus else { return };
        if at == list {
            let action = self.list.event(&Event::Key(key), &self.notes);
            self.listed(action);
        } else if at == n + 1 {
            if self.field.event(&Event::Key(key)) == Some(FieldAction::Button) {
                self.clear_note();
            }
        } else if at < n {
            if self.toolbar[at].event(&Event::Key(key)) {
                self.act(at);
            }
        } else if at > n {
            let button = self.card.buttons.get_mut(at - n - 2);
            if button.is_some_and(|b| b.event(&Event::Key(key))) {
                self.done("已執行", false);
            }
        }
    }

    fn clear_note(&mut self) {
        // SAFETY: a window of this thread.
        let _ = unsafe { SetWindowTextW(self.note, w!("")) };
        self.typed(self.note);
    }

    fn paint(&mut self) -> Result<()> {
        let mut r = RECT::default();
        // SAFETY: `r` outlives the call.
        unsafe { GetClientRect(self.hwnd, &mut r) }?;
        let size = D2D_SIZE_U { width: r.right.max(1) as u32, height: r.bottom.max(1) as u32 };
        if self.target.is_none() {
            let window = D2D1_HWND_RENDER_TARGET_PROPERTIES { hwnd: self.hwnd, pixelSize: size, ..Default::default() };
            // SAFETY: the window is alive.
            self.target = Some(unsafe { self.d2d.CreateHwndRenderTarget(&Default::default(), &window) }?);
        }
        let now = Instant::now();
        let (shapes, caret) = self.frame(now);
        let px = |v: f32| (v * self.scale).round() as i32;
        let area = RECT { left: px(caret.x), top: px(caret.y), right: px(caret.right()), bottom: px(caret.bottom()) };
        IME.with(|i| i.place(self.hwnd, area));
        let Some(target) = &self.target else { return Ok(()) };
        // SAFETY: drawing is between BeginDraw and EndDraw.
        unsafe {
            target.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            let _ = target.Resize(&size);
            target.BeginDraw();
            let drawn = self.renderer.draw(target, &shapes);
            // A lost device: the next frame makes a new target.
            if target.EndDraw(None, None).is_err() {
                self.target = None;
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
            drawn
        }
    }

    /// The shapes, and where the caret of the text area is.
    fn frame(&mut self, now: Instant) -> (Vec<fast_ui::paint::Shape>, Rect) {
        let t = self.theme;
        let bounds = self.size();
        let mut p = Painter::new(t, self.scale, &self.renderer);
        p.fill(bounds, 0.0, t.bg);
        for b in &self.toolbar {
            b.paint(&mut p);
        }
        self.field.paint(&mut p);
        self.card.paint(&mut p);
        self.list.paint(&mut p, &self.notes);
        let view = Rect::new(520.0, 128.0, 228.0, 160.0);
        p.fill(view, 0.0, t.surface);
        p.clip(view, |p| {
            let (x, y) = (self.bars[1].offset() as f32, self.bars[0].offset() as f32);
            for i in 0..40 {
                let r = Rect::new(view.x + 8.0 - x, view.y + i as f32 * 20.0 - y, 560.0, 20.0);
                let line = format!("第 {} 列：直向與橫向捲軸示範內容，可以拖曳滑塊或點軌道。", i + 1);
                p.text(Text::new(r, &line, Font::Body, t.text));
            }
        });
        for bar in &self.bars {
            bar.paint(&mut p);
        }
        // SAFETY: no pointers.
        let caret = self.typing.paint(&mut p, unsafe { GetFocus() } == self.hwnd);
        self.toast.paint(&mut p);
        self.tip.paint(&mut p, bounds, now);
        if self.palette_open {
            self.palette.paint(&mut p, &self.found);
        }
        if self.mention_open {
            let found = self.mention_results();
            self.mention.paint(&mut p, &found);
        }
        (p.finish(), caret)
    }

    /// Draws again and asks to be woken for what comes or goes next.
    fn refresh(&mut self) {
        let now = Instant::now();
        let next = self.tip.wake(now).into_iter().chain(self.toast.wake(now)).min();
        // SAFETY: a window of this thread.
        unsafe {
            match next {
                Some(at) => {
                    let ms = at.saturating_duration_since(now).as_millis() as u32 + 1;
                    SetTimer(Some(self.hwnd), TIMER, ms, None);
                }
                None => {
                    let _ = KillTimer(Some(self.hwnd), TIMER);
                }
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }
}

fn key_of(code: u16) -> Option<Key> {
    Some(match VIRTUAL_KEY(code) {
        VK_UP => Key::Up,
        VK_DOWN => Key::Down,
        VK_HOME => Key::Home,
        VK_END => Key::End,
        VK_PRIOR => Key::PageUp,
        VK_NEXT => Key::PageDown,
        VK_RETURN => Key::Enter,
        VK_TAB => Key::Tab,
        VK_SPACE => Key::Space,
        VK_ESCAPE => Key::Escape,
        _ => return None,
    })
}

/// Finishes what is being composed. Not to be called while the app is borrowed.
fn commit(hwnd: HWND) {
    if !IME.with(Ime::composing) {
        return;
    }
    let how = IME.with(|i| i.commit(hwnd));
    update(|app| {
        app.typing.finished = Some(how);
        if !IME.with(Ime::composing) {
            app.typing.drop_composition();
        }
    });
}

/// Keys that belong to the widgets, also while an edit control has the keyboard. While
/// an input method is composing, the key code is not one of these.
fn take_key(message: &MSG) -> bool {
    if message.message != WM_KEYDOWN {
        return false;
    }
    let code = message.wParam.0 as u16;
    // SAFETY: no pointers.
    let (shift, ctrl) = unsafe { (GetKeyState(VK_SHIFT.0.into()) < 0, GetKeyState(VK_CONTROL.0.into()) < 0) };
    if ctrl && shift && code == u16::from(b'P') {
        // Before the focus moves, and while the app is free to take the result.
        commit(message.hwnd);
    }
    with(|app| {
        let here = message.hwnd == app.hwnd;
        if ctrl && shift && code == u16::from(b'P') {
            app.open_palette();
        } else if ctrl && here && code == u16::from(b'Z') && app.toast.take_action() {
            app.restore();
        } else if let Some(key) = key_of(code) {
            let listing = app.palette_open || app.mention_open;
            let for_list = !matches!(key, Key::Home | Key::End | Key::Space);
            if listing && for_list {
                app.forward_to_list(&Event::Key(key));
            } else if key == Key::Tab || here && (app.focus.is_some() || key == Key::Escape) {
                // Tab leaves the edit control too. Without a focused widget the other keys
                // are the text area's.
                app.key(key, shift);
            } else {
                return false;
            }
        } else {
            return false;
        }
        app.refresh();
        true
    })
    .unwrap_or(false)
}

unsafe extern "system" fn procedure(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let at = |app: &App| {
        let v = |shift: u32| f32::from((lparam.0 >> shift) as u16 as i16) / app.scale;
        (v(0), v(16))
    };
    let mouse = |make: fn(f32, f32) -> Event| {
        update(|app| {
            let (x, y) = at(app);
            app.mouse(make(x, y));
        });
    };
    if let Some(reply) = IME.with(|i| i.message(hwnd, message, wparam, lparam)) {
        update(|app| app.typing.apply(reply.events));
        return LRESULT(reply.result);
    }
    match message {
        WM_CHAR => update(|app| app.typing.character(wparam.0 as u16)),
        // Never shown; some input methods ask it where typing happens.
        WM_SETFOCUS => {
            // SAFETY: a window of this thread.
            let _ = unsafe { CreateCaret(hwnd, None, 1, 20) };
            update(|_| {});
        }
        WM_KILLFOCUS => {
            // SAFETY: no pointers.
            let _ = unsafe { DestroyCaret() };
            update(|_| {});
        }
        WM_PAINT => {
            // Validated first, so that painting can ask for another frame.
            // SAFETY: a window of this thread.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
            if with(|app| app.paint()).is_some() {
                return LRESULT(0);
            }
        }
        WM_SIZE => update(App::layout),
        WM_MOUSEMOVE => {
            let mut track = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: `track` outlives the call.
            let _ = unsafe { TrackMouseEvent(&mut track) };
            mouse(Event::Move);
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            // The second half of a double click that closed a list must not move the focus.
            let spent = message == WM_LBUTTONDBLCLK && with(|app| app.closed_by_click) == Some(true);
            let on_list = with(|app| {
                let (x, y) = at(app);
                app.over_list(x, y)
            });
            // A click finishes what is being composed.
            commit(hwnd);
            // SAFETY: a window of this thread.
            unsafe {
                SetCapture(hwnd);
                if on_list != Some(true) && !spent {
                    let _ = SetFocus(Some(hwnd));
                }
            }
            mouse(if message == WM_LBUTTONDBLCLK { Event::DoubleClick } else { Event::Down });
        }
        WM_LBUTTONUP => {
            mouse(Event::Up);
            // SAFETY: no pointers.
            let _ = unsafe { ReleaseCapture() };
        }
        // 0x02A3 is WM_MOUSELEAVE.
        0x02A3 => update(|app| app.mouse(Event::Leave)),
        WM_CAPTURECHANGED => update(|app| app.mouse(Event::CaptureLost)),
        WM_MOUSEWHEEL => update(|app| {
            let notches = f32::from((wparam.0 >> 16) as u16 as i16) / 120.0;
            // The wheel reports the pointer on the screen.
            let mut at = POINT { x: i32::from(lparam.0 as u16 as i16), y: i32::from((lparam.0 >> 16) as u16 as i16) };
            // SAFETY: `at` outlives the call.
            let _ = unsafe { ScreenToClient(hwnd, &mut at) };
            let (x, y) = (at.x as f32 / app.scale, at.y as f32 / app.scale);
            if app.forward_to_list(&Event::Wheel(notches)) {
            } else if app.list.rect().contains(x, y) {
                app.list.event(&Event::Wheel(notches), &app.notes);
            } else {
                let bar = &mut app.bars[0];
                bar.scroll_to(bar.offset() - f64::from(notches) * 60.0);
            }
        }),
        WM_TIMER => update(|app| {
            app.toast.tick(Instant::now());
        }),
        WM_COMMAND if (wparam.0 >> 16) as u32 == EN_CHANGE => update(|app| app.typed(HWND(lparam.0 as *mut _))),
        WM_COMMAND if matches!((wparam.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => update(|app| {
            if lparam.0 == app.note.0 as isize {
                app.field.focused = (wparam.0 >> 16) as u32 == EN_SETFOCUS;
                if app.field.focused {
                    let note = app.toolbar.len();
                    app.mark_focus(Some(note), Focus::Pointer);
                }
                app.layout();
            }
        }),
        WM_CTLCOLOREDIT => {
            if let Some(brush) = with(|app| app.style.colors(HDC(wparam.0 as *mut _))) {
                return LRESULT(brush.0 as isize);
            }
        }
        WM_DPICHANGED => {
            // SAFETY: for this message, lparam points to the suggested rectangle.
            let r = unsafe { *(lparam.0 as *const RECT) };
            update(|app| {
                app.scale = f32::from(wparam.0 as u16) / 96.0;
                app.retheme();
            });
            // SAFETY: a window of this thread.
            let _ =
                unsafe { SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER) };
        }
        WM_SYSCOLORCHANGE | WM_SETTINGCHANGE => update(App::retheme),
        WM_DESTROY => {
            // SAFETY: no pointers.
            unsafe { PostQuitMessage(0) };
            return LRESULT(0);
        }
        _ => {}
    }
    // SAFETY: the arguments are the ones received.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

pub fn run(theme: Theme) -> Result<()> {
    // SAFETY: plain window setup; every string is static and null-terminated.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let instance = HINSTANCE::from(GetModuleHandleW(None)?);
        let class = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: w!("fast-ui-gallery"),
            ..Default::default()
        };
        RegisterClassW(&class);
        let style = WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN;
        let hwnd = CreateWindowExW(
            Default::default(),
            class.lpszClassName,
            w!("fast-ui gallery"),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            None,
            None,
            Some(instance),
            None,
        )?;
        let edit = |style: u32| {
            let style = WS_CHILD | WINDOW_STYLE(style | ES_AUTOHSCROLL as u32);
            let (class, parent) = (w!("EDIT"), Some(hwnd));
            CreateWindowExW(Default::default(), class, None, style, 0, 0, 0, 0, parent, None, Some(instance), None)
        };
        let (note, query) = (edit(0)?, edit(0)?);
        let renderer = Renderer::new()?;
        let scale = GetDpiForWindow(hwnd) as f32 / 96.0;
        let style = renderer.edit_style(&theme, scale, Font::Body);
        let buttons =
            vec![Button::new("重新載入", ButtonKind::Primary), Button::new("保留我的版本", ButtonKind::Normal)];
        let card = Card::new(
            CardKind::Warning,
            "檔案在別處被修改",
            "「工作日誌」在開啟之後，被另一個程式寫入過。",
            "重新載入會放棄尚未儲存的修改。",
            buttons,
        );
        let palette = CommandList::with_input("沒有符合的項目", "輸入檔名或指令");
        let mut field = Field::new("例如：請 @王小明 確認");
        field.label = "備註（輸入 @ 提及某人）".into();
        field.button = Some(Button::icon_only(Icon::Close, "清除"));
        let mut list = List::two_line("還沒有任何筆記").with_action("新增筆記");
        list.update(&notes());
        let mut bars = [Scrollbar::new(Axis::Vertical), Scrollbar::new(Axis::Horizontal)];
        bars[0].set_range(800.0, 160.0);
        bars[1].set_range(576.0, 228.0);
        let mut app = App {
            hwnd,
            renderer,
            d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
            target: None,
            theme,
            dark: theme == DARK,
            scale,
            style,
            note,
            query,
            toolbar: vec![
                Button::new("萬用搜尋", ButtonKind::Primary).with_icon(Icon::Search),
                Button::new("淺色／深色", ButtonKind::Normal),
                Button::new("刪除檔案", ButtonKind::Danger).with_icon(Icon::Trash),
                Button::icon_only(Icon::Plus, "新增"),
            ],
            focus: None,
            card,
            toast: Toast::default(),
            tip: Tooltip::default(),
            palette,
            palette_open: false,
            mention: CommandList::new("找不到人"),
            mention_open: false,
            bars,
            field,
            list,
            notes: notes(),
            deleted: None,
            all: commands(),
            found: Sample(vec![]),
            closed_by_click: false,
            typing: Typing::default(),
        };
        app.retheme();
        APP.with(|a| *a.borrow_mut() = Some(app));
        let _ = ShowWindow(hwnd, SW_SHOW);
        with(|app| app.layout());
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).as_bool() {
            if !take_key(&message) {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        APP.with(|a| a.borrow_mut().take());
    }
    Ok(())
}
