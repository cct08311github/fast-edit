//! The widgets in a window, to try them: buttons with Tab, a command bar (Ctrl+P), a
//! text field where typing `@` opens a mention list, a list whose selected note the
//! delete button removes, both scrollbars, tooltips and messages.
use crate::interaction::{
    complete_mention, decode, finish_draw, mention_at, paint_with_retry, EditText, ListClick, ToastPress,
};
use crate::scene::{commands, notes, people, Sample};
use fast_ui::d2d::{system_theme, EditStyle, Renderer};
use fast_ui::icons::Icon;
use fast_ui::input::{Event, Key};
use fast_ui::paint::{Font, Painter, Rect, Text};
use fast_ui::theme::{Theme, DARK, HEIGHT, LIGHT};
use fast_ui::widgets::*;
use std::cell::RefCell;
use std::ops::Range;
use std::rc::{Rc, Weak};
use std::time::Instant;
use windows::core::{w, Result};
#[cfg(test)]
use windows::core::PCWSTR;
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
const ADD: usize = 3;
const TIMER: usize = 1;
const VIEW: Rect = Rect { x: 520.0, y: 128.0, w: 228.0, h: 160.0 };

const EM_GETSEL: u32 = 0x00B0;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_GETLIMITTEXT: u32 = 0x00D5;

#[derive(Default)]
enum PaletteFocus {
    #[default]
    Parent,
    Note,
    Control(usize, Focus),
}

struct App {
    hwnd: HWND,
    renderer: Renderer,
    d2d: ID2D1Factory,
    target: Option<ID2D1HwndRenderTarget>,
    theme: Theme,
    dark: bool,
    scale: f32,
    style: Rc<EditStyle>,
    /// The field one can type `@` in, its edit control and the command bar's.
    field: Field,
    note: HWND,
    query: HWND,
    restore_note: bool,
    list_click: ListClick,
    toast_press: ToastPress,
    toolbar: Vec<Button>,
    focus: Option<usize>,
    card: Card,
    toast: Toast,
    tip: Tooltip,
    palette: CommandList,
    palette_open: bool,
    palette_focus: PaletteFocus,
    mention: CommandList,
    mention_query: Option<Range<usize>>,
    bars: [Scrollbar; 2],
    list: List,
    notes: Sample,
    /// What was deleted last, and where it was.
    deleted: Option<(usize, (u64, Row, bool))>,
    all: Sample,
    found: Sample,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
    // An EDIT can ask for its colours synchronously while APP is mutably borrowed.
    static EDIT_STYLE: RefCell<Weak<EditStyle>> = const { RefCell::new(Weak::new()) };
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

fn dpi_scale(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// A short read or incomplete surrogate pair must never be written back into the edit.
fn read_edit(edit: HWND) -> Option<EditText> {
    if edit.is_invalid() {
        return None;
    }
    // SAFETY: the slice length fits the signed count expected by GetWindowTextW.
    // Leave one spare unit before the terminator so even a growing value is detected.
    unsafe {
        SetLastError(ERROR_SUCCESS);
        let len = GetWindowTextLengthW(edit);
        if len < 0 || (len == 0 && GetLastError() != ERROR_SUCCESS) {
            return None;
        }
        let size = len.checked_add(2)? as usize;
        let mut buf = Vec::new();
        buf.try_reserve_exact(size).ok()?;
        buf.resize(size, 0);
        SetLastError(ERROR_SUCCESS);
        let n = GetWindowTextW(edit, &mut buf);
        if n != len || (n == 0 && GetLastError() != ERROR_SUCCESS) {
            return None;
        }
        decode(&buf[..n as usize])
    }
}

fn text_of(edit: HWND) -> Option<String> {
    match read_edit(edit)? {
        EditText::Complete(s) => Some(s),
        EditText::Pending => None,
    }
}

/// Use both DWORD outputs: the packed return value truncates long positions.
fn selection_of(edit: HWND) -> Option<Range<usize>> {
    let (mut start, mut end) = (u32::MAX, u32::MAX);
    // SAFETY: both output pointers are valid throughout this synchronous EDIT call.
    unsafe {
        SendMessageW(
            edit,
            EM_GETSEL,
            Some(WPARAM(std::ptr::from_mut(&mut start) as usize)),
            Some(LPARAM(std::ptr::from_mut(&mut end) as isize)),
        );
    }
    (start <= end && end != u32::MAX).then_some(start as usize..end as usize)
}

fn caret_of(edit: HWND) -> Option<usize> {
    selection_of(edit).filter(Range::is_empty).map(|range| range.start)
}

fn set_caret(edit: HWND, at: usize) {
    select(edit, at..at);
}

fn select(edit: HWND, range: Range<usize>) {
    // SAFETY: the endpoints are UTF-16 positions, not pointers.
    unsafe { SendMessageW(edit, EM_SETSEL, Some(WPARAM(range.start)), Some(LPARAM(range.end as isize))) };
}

/// Replace one selection as a native undoable edit. Both ranges and the
/// expected (terminated) result are in UTF-16 units.
fn replace_note(edit: HWND, old: Range<usize>, expected: &[u16], caret: usize) -> bool {
    let Some(before) = selection_of(edit) else { return false };
    let Some(result) = expected.strip_suffix(&[0]) else { return false };
    let Some(insert) = result.get(old.start..caret) else { return false };
    // SAFETY: a live EDIT of this thread; no pointer argument.
    let limit = unsafe { SendMessageW(edit, EM_GETLIMITTEXT, None, None) }.0;
    if limit <= 0 || result.len() > limit as usize {
        return false;
    }
    let replacement: Vec<_> = insert.iter().copied().chain([0]).collect();
    select(edit, old.clone());
    if selection_of(edit) != Some(old) {
        select(edit, before);
        return false;
    }
    // SAFETY: the terminated replacement lives through the synchronous call.
    // TRUE lets EDIT undo it. The message has no success return value.
    unsafe { SendMessageW(edit, EM_REPLACESEL, Some(WPARAM(1)), Some(LPARAM(replacement.as_ptr() as isize))) };
    if !text_of(edit).is_some_and(|s| s.encode_utf16().eq(result.iter().copied())) {
        select(edit, before);
        return false;
    }
    set_caret(edit, caret);
    true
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
        let _ = unsafe {
            SetWindowPos(edit, None, px(r.x), px(r.y), px(r.right()) - px(r.x), px(r.bottom()) - px(r.y), flags)
        };
    }

    fn layout(&mut self) {
        let bounds = self.size();
        let mut x = 24.0;
        for b in &mut self.toolbar {
            let w = b.width(&self.renderer);
            b.rect = Rect::new(x, 24.0, w, HEIGHT);
            x += w + 8.0;
        }
        self.field.place(24.0, 72.0, 420.0, &self.renderer);
        self.card.place(24.0, 176.0, 460.0, &self.renderer);
        self.list.set_rect(Rect::new(520.0, 320.0, 240.0, 3.0 * self.list.row_height()));
        self.toast.place(bounds, &self.renderer);
        self.bars[0].rect = Rect::new(VIEW.right(), VIEW.y, Scrollbar::WIDTH, VIEW.h);
        self.bars[1].rect = Rect::new(VIEW.x, VIEW.bottom(), VIEW.w, Scrollbar::WIDTH);
        if self.field.editing() && !self.palette_open {
            self.show(self.note, self.field.edit_rect());
        } else {
            // SAFETY: a window of this thread.
            let _ = unsafe { ShowWindow(self.note, SW_HIDE) };
        }
        if self.palette_open {
            let height = self.palette.height(self.found.0.len(), 8);
            self.palette.set_rect(place_center(bounds, 560.0, height));
            if let Some(input) = self.palette.input.as_ref().filter(|field| field.editing()) {
                self.show(self.query, input.edit_rect());
            } else {
                // SAFETY: the palette owns the live query EDIT.
                let _ = unsafe { ShowWindow(self.query, SW_HIDE) };
            }
        }
        if self.mention_open() {
            let mut at = POINT::default();
            // SAFETY: `at` outlives the call. The caret is the focused note's.
            let _ = unsafe { GetCaretPos(&mut at) };
            let edit = self.field.edit_rect();
            let caret = Rect::new(edit.x + at.x as f32 / self.scale, edit.y, 1.0, edit.h);
            let height = self.mention.height(self.mention_results().0.len(), 8);
            self.mention.set_rect(place_at_caret(caret, bounds, 260.0, height));
        }
    }

    fn mention_open(&self) -> bool {
        self.mention_query.is_some()
    }

    fn mention_results(&self) -> Sample {
        let Some(range) = self.mention_query.clone() else { return Sample(vec![]) };
        filtered(&people(), &self.field.value[range])
    }

    fn open_palette(&mut self) {
        if self.palette_open {
            self.focus_query();
            return;
        }
        self.palette_focus = if self.field.focused || self.restore_note {
            PaletteFocus::Note
        } else if let Some(at) = self.focus {
            let button = self.toolbar.iter().chain(&self.card.buttons).nth(at);
            PaletteFocus::Control(at, button.map_or(self.list.focus, |b| b.focus))
        } else {
            PaletteFocus::Parent
        };
        // A shortcut can interrupt a held button or drag beneath the new list.
        self.mouse(Event::CaptureLost);
        self.mouse(Event::Leave);
        self.tip.hide();
        (self.palette_open, self.mention_query) = (true, None);
        self.restore_note = false;
        self.focus_control(None, Focus::None);
        self.palette.reset();
        self.found = filtered(&self.all, "");
        self.palette.update(&self.found);
        if let Some(i) = &mut self.palette.input {
            i.value.clear();
        }
        self.field.focused = false;
        // SAFETY: a window of this thread.
        let _ = unsafe { SetWindowTextW(self.query, w!("")) };
        self.focus_query();
    }

    fn focus_query(&mut self) {
        if let Some(input) = &mut self.palette.input {
            input.focused = true;
            self.layout();
            // SAFETY: the open palette owns the live query EDIT.
            let _ = unsafe { SetFocus(Some(self.query)) };
        }
    }

    fn close_lists(&mut self) {
        self.mention_query = None;
        if std::mem::take(&mut self.palette_open) {
            if let Some(input) = &mut self.palette.input {
                input.focused = false;
            }
            // SAFETY: both windows belong to this thread.
            let _ = unsafe { ShowWindow(self.query, SW_HIDE) };
            match std::mem::take(&mut self.palette_focus) {
                PaletteFocus::Note => return self.edit_note(),
                PaletteFocus::Control(at, source) => self.focus_control(Some(at), source),
                PaletteFocus::Parent => {}
            }
            // SAFETY: the closed palette returns focus to its live parent.
            let _ = unsafe { SetFocus(Some(self.hwnd)) };
        }
        self.layout();
    }

    /// The text in one of the edit controls changed.
    fn typed(&mut self, edit: HWND) {
        if edit != self.note && !(edit == self.query && self.palette_open) {
            return;
        }
        let text = match read_edit(edit) {
            Some(EditText::Complete(s)) => s,
            Some(EditText::Pending) => return,
            None => {
                self.close_lists();
                self.done("無法讀取完整文字，請確認輸入後再試。", false);
                return;
            }
        };
        if edit == self.query {
            self.found = filtered(&self.all, &text);
            if let Some(input) = &mut self.palette.input {
                input.value = text;
            }
            self.palette.update(&self.found);
        } else {
            self.field.error = text.contains('/').then(|| "不能含有「/」，請改用其他符號。".into());
            let query = if self.palette_open { None } else { caret_of(edit).and_then(|at| mention_at(&text, at)) };
            self.field.value = text;
            if query.is_some() && !self.mention_open() {
                self.mouse(Event::CaptureLost);
                self.mouse(Event::Leave);
                self.mention.reset();
            }
            self.mention_query = query;
            if self.mention_open() {
                let found = self.mention_results();
                self.mention.update(&found);
            }
        }
        self.layout();
    }

    fn done(&mut self, words: &str, undo: bool) {
        if !undo {
            self.deleted = None;
        }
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
            ADD => {
                let last = self.notes.0.iter().map(|row| row.0).max().unwrap_or(0);
                let Some(id) = last.checked_add(1) else { return };
                let note = Row { text: format!("新筆記 {id}"), icon: Some(Icon::File), ..Row::default() };
                self.notes.0.push((id, note, true));
                self.list.update(&self.notes);
                self.list.select(self.notes.0.len() - 1, &self.notes);
                self.done("已新增", false);
            }
            _ => {}
        }
    }

    fn card_action(&mut self, button: usize) {
        self.done(if button == 0 { "已重新載入" } else { "保留了目前的版本" }, false);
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
            self.done("已復原", false);
        }
    }

    fn listed(&mut self, action: Option<ListAction>) {
        match action {
            Some(ListAction::Activated(i)) => {
                let name = self.notes.0.get(i).map_or(String::new(), |r| r.1.text.clone());
                self.done(&format!("開啟「{name}」"), false);
            }
            Some(ListAction::EmptyAction) => {
                self.deleted = None;
                self.toast.hide();
                self.notes = notes();
                self.list.update(&self.notes);
            }
            Some(ListAction::Selected(_)) | None => {}
        }
    }

    /// Gives the note field the keyboard.
    fn edit_note(&mut self) {
        self.focus_control(None, Focus::None);
        self.field.focused = true;
        self.layout();
        // SAFETY: a window of this thread.
        let _ = unsafe { SetFocus(Some(self.note)) };
    }

    fn retheme(&mut self) {
        self.theme = system_theme().unwrap_or(if self.dark { DARK } else { LIGHT });
        let next = Rc::new(self.renderer.edit_style(&self.theme, self.scale));
        EDIT_STYLE.with_borrow_mut(|style| *style = Rc::downgrade(&next));
        next.apply(self.note, "");
        next.apply(self.query, "輸入檔名或指令");
        // Both edits have released the old font.
        self.style = next;
    }

    fn picked(&mut self, palette: bool, index: usize) {
        // A late EN_CHANGE or a split surrogate must not act on an older result.
        let (edit, value) = if palette {
            let Some(input) = &self.palette.input else { return };
            (self.query, &input.value)
        } else {
            (self.note, &self.field.value)
        };
        if text_of(edit).as_ref() != Some(value) {
            self.typed(edit);
            return;
        }
        if palette {
            let Some(row) = self.found.0.get(index) else { return };
            let name = row.1.text.clone();
            self.close_lists();
            self.done(&format!("已執行「{name}」"), false);
        } else {
            let Some(query) = self.mention_query.clone() else { return };
            // Moving the caret or selecting a range does not send EN_CHANGE.
            if caret_of(edit).and_then(|at| mention_at(value, at)) != Some(query.clone()) {
                self.typed(edit);
                return;
            }
            let found = self.mention_results();
            let Some(row) = found.0.get(index) else { return };
            // Include the @ so even an empty query replaces a selection.
            let start = value[..query.start].encode_utf16().count() - 1;
            let end = value[..query.end].encode_utf16().count();
            let (text, caret) = complete_mention(value, query, &row.1.text);
            self.mention_query = None;
            if !replace_note(self.note, start..end, &text, caret) {
                self.typed(self.note);
                self.done("無法更新備註，請確認輸入後再試。", false);
                return;
            }
            // The notice of the change finds the window busy here.
            self.typed(self.note);
        }
    }

    /// Whether a point is on the open list, which takes no focus from the edit control.
    fn over_list(&self, x: f32, y: f32) -> bool {
        (self.palette_open && self.palette.rect().contains(x, y))
            || (self.mention_open() && self.mention.rect().contains(x, y))
    }

    /// An event for whichever list is open; true if a list took it.
    fn dispatch_list(&mut self, event: &Event) -> bool {
        let (palette, action) = if self.palette_open {
            (true, self.palette.event(event, &self.found))
        } else if self.mention_open() {
            let found = self.mention_results();
            (false, self.mention.event(event, &found))
        } else {
            return false;
        };
        match action {
            Some(CommandAction::Picked(i)) => self.picked(palette, i),
            Some(CommandAction::Dismissed) => self.close_lists(),
            Some(CommandAction::InputFocus) => self.focus_query(),
            Some(CommandAction::InputButton) | None => {}
        }
        true
    }

    fn focus_control(&mut self, at: Option<usize>, source: Focus) {
        self.focus = at;
        for (i, b) in self.toolbar.iter_mut().chain(&mut self.card.buttons).enumerate() {
            b.focus = if at == Some(i) { source } else { Focus::None };
        }
        let list = self.toolbar.len() + self.card.buttons.len();
        self.list.focus = if at == Some(list) { source } else { Focus::None };
    }

    fn mouse(&mut self, event: Event) {
        if self.list_click.absorbs(event) {
            return;
        }
        let now = Instant::now();
        // The list is on top: what happens over it goes to nothing below.
        if self.palette_open || self.mention_open() {
            if matches!(event, Event::Down(x, y) | Event::DoubleClick(x, y) if !self.over_list(x, y)) {
                // A pointer dismissal lands on the window, not the previous control.
                self.palette_focus = PaletteFocus::Parent;
                self.close_lists();
            } else {
                self.dispatch_list(&event);
            }
            if !self.palette_open && !self.mention_open() && matches!(event, Event::Down(..) | Event::Up(..)) {
                self.list_click = ListClick::Closed;
            }
            return;
        }
        let covered = self.toast_press.absorbs(event, self.toast.is_open().then(|| self.toast.rect()));
        if self.toast.event(&event, now) {
            self.restore();
        }
        if covered {
            // Clear stale hover/press state without giving any covered control the click.
            self.controls(Event::Leave, now);
            if !matches!(event, Event::Move(..)) {
                self.controls(Event::CaptureLost, now);
            }
            if matches!(event, Event::Up(..)) {
                self.list_click = ListClick::Closed;
            }
            return;
        }
        self.controls(event, now);
    }

    fn controls(&mut self, event: Event, now: Instant) {
        let action = self.list.event(&event, &self.notes);
        self.listed(action);
        match self.field.event(&event) {
            Some(FieldAction::Focus) => self.edit_note(),
            Some(FieldAction::Button) => {
                let cleared = text_of(self.note).is_some_and(|s| {
                    s.is_empty() || replace_note(self.note, 0..s.encode_utf16().count(), &[0], 0)
                });
                self.typed(self.note);
                if !cleared {
                    self.done("無法清除備註，請確認輸入後再試。", false);
                }
            }
            None => {}
        }
        let mut clicked = None;
        for (i, b) in self.toolbar.iter_mut().enumerate() {
            if b.event(&event) {
                clicked = Some(i);
            }
        }
        match event {
            Event::Down(x, y) | Event::DoubleClick(x, y) => {
                self.tip.hide();
                // A clicked list takes the arrow keys from then on.
                let at = if self.list.rect().contains(x, y) {
                    Some(self.toolbar.len() + self.card.buttons.len())
                } else {
                    self.toolbar.iter().chain(&self.card.buttons).position(|b| b.rect.contains(x, y))
                };
                self.focus_control(at, Focus::Pointer);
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
            self.card_action(i);
        }
        if let Some(i) = clicked {
            self.act(i);
        }
    }

    /// Tab goes round the toolbar, the card's buttons, list and note; other keys go to
    /// the one there.
    fn key(&mut self, key: Key, shift: bool) {
        let n = self.toolbar.len();
        let buttons = n + self.card.buttons.len();
        if key == Key::Tab {
            let note = buttons + 1;
            let current = if self.field.focused { Some(note) } else { self.focus };
            let at = next_focus(current, note + 1, shift, |i| i != note || !self.field.disabled);
            if at == Some(note) {
                self.edit_note();
                return;
            }
            if self.field.focused {
                self.field.focused = false;
                // SAFETY: this window owns the note. Its focus notification is synchronous.
                let _ = unsafe { SetFocus(Some(self.hwnd)) };
                self.layout();
            }
            self.focus_control(at, Focus::Keyboard);
            return;
        }
        let Some(at) = self.focus else { return };
        if at == buttons {
            let action = self.list.event(&Event::Key(key), &self.notes);
            self.listed(action);
            return;
        }
        let there = self.toolbar.iter_mut().chain(&mut self.card.buttons).nth(at);
        let pressed = there.is_some_and(|b| b.event(&Event::Key(key)));
        if pressed && at < n {
            self.act(at);
        } else if pressed {
            self.card_action(at - n);
        }
    }

    fn wheel(&mut self, x: f32, y: f32, notches: f32) {
        let event = Event::Wheel(notches);
        if self.dispatch_list(&event) || (self.toast.is_open() && self.toast.rect().contains(x, y)) {
            return;
        }
        if self.list.rect().contains(x, y) {
            self.list.event(&event, &self.notes);
        } else if VIEW.contains(x, y) || self.bars.iter().any(|bar| bar.rect.contains(x, y)) {
            let bar = &mut self.bars[0];
            bar.scroll_to(bar.offset + f64::from(notches) * 60.0);
        }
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
        let shapes = self.frame(now);
        let target = self.target.as_ref().ok_or(E_FAIL)?;
        // SAFETY: drawing is between BeginDraw and EndDraw.
        unsafe {
            target.SetDpi(96.0 * self.scale, 96.0 * self.scale);
            target.Resize(&size)?;
            target.BeginDraw();
            let drawn = self.renderer.draw(target, &shapes);
            // Pair every BeginDraw, even when a shape failed to render.
            let ended = target.EndDraw(None, None);
            finish_draw(drawn, ended, device_lost)
        }
    }

    fn frame(&self, now: Instant) -> Vec<fast_ui::paint::Shape> {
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
        let view = VIEW;
        p.fill(view, 0.0, t.surface);
        p.clip(view, |p| {
            let (x, y) = (self.bars[1].offset as f32, self.bars[0].offset as f32);
            for i in 0..40 {
                let r = Rect::new(view.x + 8.0 - x, view.y + i as f32 * 20.0 - y, 560.0, 20.0);
                let line = format!("第 {} 列：直向與橫向捲軸示範內容，可以拖曳滑塊或點軌道。", i + 1);
                p.text(Text::new(r, &line, Font::Body, t.text));
            }
        });
        for bar in &self.bars {
            bar.paint(&mut p);
        }
        self.toast.paint(&mut p);
        self.tip.paint(&mut p, bounds, now);
        if self.palette_open {
            self.palette.paint(&mut p, &self.found);
        }
        if self.mention_open() {
            self.mention.paint(&mut p, &self.mention_results());
        }
        p.finish()
    }

    /// Draws again and asks to be woken for what comes or goes next.
    fn refresh(&mut self) {
        let now = Instant::now();
        let next = self.tip.wake(now).into_iter().chain(self.toast.wake()).min();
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

fn device_lost(error: &windows::core::Error) -> bool {
    error.code() == D2DERR_RECREATE_TARGET
}

fn paint_window(mut paint: impl FnMut(&mut App) -> Result<()>) -> Option<Result<()>> {
    with(|app| {
        paint_with_retry(
            |retry| {
                if retry {
                    app.target = None;
                }
                paint(app)
            },
            device_lost,
        )
    })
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

/// Keys that belong to the widgets, also while an edit control has the keyboard. While
/// an input method is composing, the key code is not one of these.
fn take_key(message: &MSG) -> bool {
    if message.message != WM_KEYDOWN {
        return false;
    }
    // SAFETY: no pointers.
    let down = |key: VIRTUAL_KEY| unsafe { GetKeyState(key.0.into()) < 0 };
    take_key_with(message, down(VK_SHIFT), down(VK_CONTROL), down(VK_MENU))
}

fn take_key_with(message: &MSG, shift: bool, ctrl: bool, alt: bool) -> bool {
    // AltGr can present as Ctrl+Alt. Let EDIT and the keyboard layout handle it.
    if alt {
        return false;
    }
    let code = message.wParam.0 as u16;
    let repeat = message.lParam.0 & (1 << 30) != 0;
    with(|app| {
        if ctrl && !shift && code == VK_Z.0 {
            // EDIT owns its undo history. Never turn its shortcut into a list edit.
            if message.hwnd != app.hwnd || app.palette_open || app.mention_open()
                || app.deleted.is_none() || !app.toast.is_open()
            {
                return false;
            }
            if !repeat {
                app.restore();
            }
        } else if ctrl && !shift && code == VK_P.0 {
            if !repeat {
                app.open_palette();
            }
        } else if let Some(key) = key_of(code) {
            let listing = app.palette_open || app.mention_open();
            let for_list = !matches!(key, Key::Home | Key::End | Key::Space);
            let parent = message.hwnd == app.hwnd || (message.hwnd == app.note && key == Key::Tab);
            let handled = if listing { for_list } else { parent };
            if !handled {
                return false;
            }
            // Never turn a held key into a second action. EDIT still gets ordinary spaces.
            if repeat && matches!(key, Key::Enter | Key::Space) {
                return true;
            }
            if listing {
                app.dispatch_list(&Event::Key(key));
            } else {
                app.key(key, shift);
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
    match message {
        WM_PAINT => {
            // SAFETY: a window of this thread.
            let _ = unsafe { ValidateRect(Some(hwnd), None) };
            if let Some(result) = paint_window(App::paint) {
                if let Err(error) = result {
                    // SAFETY: return the failed HRESULT through this thread's message loop.
                    unsafe { PostQuitMessage(error.code().0) };
                }
                return LRESULT(0);
            }
        }
        WM_SIZE => update(App::layout),
        WM_ACTIVATE if u32::from(wparam.0 as u16) == WA_INACTIVE => update(|app| {
            app.restore_note = app.field.focused && !app.palette_open;
            app.mention_query = None;
        }),
        WM_SETFOCUS => update(|app| {
            if app.palette_open {
                app.focus_query();
            } else if std::mem::take(&mut app.restore_note) {
                app.edit_note();
            }
        }),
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
            // Moving focus first would dismiss a mention before it can consume the click.
            let focus_parent = with(|app| {
                let (x, y) = at(app);
                !app.palette_open
                    && !app.mention_open()
                    && !(app.toast.is_open() && app.toast.rect().contains(x, y))
                    && !(message == WM_LBUTTONDBLCLK && app.list_click == ListClick::Closed)
            });
            // SAFETY: a window of this thread.
            unsafe {
                SetCapture(hwnd);
                if focus_parent == Some(true) {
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
        WM_MOUSEWHEEL => {
            let mut p = POINT { x: lparam.0 as i16 as i32, y: (lparam.0 >> 16) as i16 as i32 };
            // SAFETY: the window is live and the signed screen point outlives the call.
            if unsafe { ScreenToClient(hwnd, &mut p) }.as_bool() {
                let notches = -f32::from((wparam.0 >> 16) as u16 as i16) / 120.0;
                update(|app| app.wheel(p.x as f32 / app.scale, p.y as f32 / app.scale, notches));
            }
            return LRESULT(0);
        }
        WM_TIMER => update(|app| {
            if app.toast.tick(Instant::now()) {
                app.deleted = None;
            }
        }),
        WM_COMMAND if (wparam.0 >> 16) as u32 == EN_CHANGE => update(|app| app.typed(HWND(lparam.0 as *mut _))),
        WM_COMMAND if matches!((wparam.0 >> 16) as u32, EN_SETFOCUS | EN_KILLFOCUS) => update(|app| {
            if lparam.0 == app.note.0 as isize {
                app.field.focused = (wparam.0 >> 16) as u32 == EN_SETFOCUS;
                if app.field.focused {
                    app.focus_control(None, Focus::None);
                } else {
                    app.mention_query = None;
                }
                app.layout();
            } else if app.palette_open && lparam.0 == app.query.0 as isize {
                if let Some(input) = &mut app.palette.input {
                    input.focused = (wparam.0 >> 16) as u32 == EN_SETFOCUS;
                }
                app.layout();
            }
        }),
        WM_CTLCOLOREDIT => {
            if let Some(style) = EDIT_STYLE.with_borrow(Weak::upgrade) {
                let brush = style.colors(HDC(wparam.0 as *mut _));
                return LRESULT(brush.0 as isize);
            }
        }
        WM_DPICHANGED if lparam.0 == 0 => return LRESULT(0),
        WM_DPICHANGED => {
            // SAFETY: for this message, lparam points to the suggested rectangle.
            let r = unsafe { *(lparam.0 as *const RECT) };
            update(|app| {
                app.scale = dpi_scale(u32::from(wparam.0 as u16));
                app.retheme();
                app.layout();
            });
            // SAFETY: a window of this thread.
            let _ = unsafe {
                SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE)
            };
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

fn has_message(status: i32) -> Result<bool> {
    match status {
        -1 => Err(windows::core::Error::from_thread()),
        0 => Ok(false),
        _ => Ok(true),
    }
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
        let app = build(hwnd, instance, theme).inspect_err(|_| {
            let _ = DestroyWindow(hwnd);
        })?;
        APP.with(|a| *a.borrow_mut() = Some(app));
        let _ = ShowWindow(hwnd, SW_SHOW);
        with(|app| app.layout());
        let mut message = MSG::default();
        let result = loop {
            match has_message(GetMessageW(&mut message, None, 0, 0).0) {
                Ok(true) => {}
                Ok(false) => break windows::core::HRESULT(message.wParam.0 as i32).ok(),
                Err(error) => break Err(error),
            }
            if !take_key(&message) {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        };
        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
        APP.with(|a| a.borrow_mut().take());
        result
    }
}

fn build(hwnd: HWND, instance: HINSTANCE, theme: Theme) -> Result<App> {
    // SAFETY: the parent owns both child windows; class names are static.
    unsafe {
        let edit = |style: u32| {
            let style = WS_CHILD | WINDOW_STYLE(style | ES_AUTOHSCROLL as u32);
            let (class, parent) = (w!("EDIT"), Some(hwnd));
            CreateWindowExW(Default::default(), class, None, style, 0, 0, 0, 0, parent, None, Some(instance), None)
        };
        let (note, query) = (edit(0)?, edit(0)?);
        let renderer = Renderer::new()?;
        let scale = dpi_scale(GetDpiForWindow(hwnd));
        let style = Rc::new(renderer.edit_style(&theme, scale));
        let buttons = vec![Button::new("重新載入", ButtonKind::Primary), Button::new("保留我的版本", ButtonKind::Normal)];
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
        (bars[0].content, bars[0].view) = (800.0, 160.0);
        (bars[1].content, bars[1].view) = (576.0, 228.0);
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
            restore_note: false,
            list_click: ListClick::default(),
            toast_press: ToastPress::default(),
            toolbar: vec![
                Button { icon: Some(Icon::Search), ..Button::new("萬用搜尋", ButtonKind::Primary) },
                Button::new("淺色／深色", ButtonKind::Normal),
                Button::new("刪除檔案", ButtonKind::Danger),
                Button::icon_only(Icon::Plus, "新增"),
            ],
            focus: None,
            card,
            toast: Toast::default(),
            tip: Tooltip::default(),
            palette,
            palette_open: false,
            palette_focus: PaletteFocus::Parent,
            mention: CommandList::new("找不到人"),
            mention_query: None,
            bars,
            field,
            list,
            notes: notes(),
            deleted: None,
            all: commands(),
            found: Sample(vec![]),
        };
        app.retheme();
        Ok(app)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Hidden(HWND);

    #[test]
    fn failed_message_read_does_not_dispatch_a_stale_message() {
        assert!(has_message(1).unwrap());
        assert!(!has_message(0).unwrap());
        // SAFETY: this only sets the error on the current test thread.
        unsafe { SetLastError(ERROR_INVALID_WINDOW_HANDLE) };
        assert_eq!(has_message(-1).unwrap_err().code(), ERROR_INVALID_WINDOW_HANDLE.to_hresult());
    }

    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: this test owns the hidden parent and both of its child edits.
            let result = unsafe { DestroyWindow(self.0) };
            if !std::thread::panicking() {
                result.unwrap();
            }
        }
    }

    fn hidden_gallery() -> (App, Hidden) {
        // SAFETY: the test uses a standard window class and owns the window on this thread.
        let (parent, instance) = unsafe {
            let instance = HINSTANCE::from(GetModuleHandleW(None).unwrap());
            let hwnd = CreateWindowExW(
                Default::default(), w!("STATIC"), None, WS_POPUP, 0, 0, 800, 600,
                None, None, Some(instance), None,
            ).unwrap();
            (Hidden(hwnd), instance)
        };
        let mut app = build(parent.0, instance, LIGHT).unwrap();
        app.scale = 1.0;
        app.retheme();
        app.layout();
        (app, parent)
    }

    fn gallery(check: impl FnOnce(&mut App)) {
        let (mut app, controls) = hidden_gallery();
        // The controls must go away before the style holding their font does.
        let _controls = controls;
        check(&mut app);
    }

    fn routed(check: impl FnOnce(HWND, HWND, HWND)) {
        let (app, controls) = hidden_gallery();
        let handles = (app.hwnd, app.note, app.query);
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        check(handles.0, handles.1, handles.2);
        drop(controls);
        APP.with(|slot| slot.borrow_mut().take());
    }

    #[test]
    fn an_undo_or_toast_body_press_never_reaches_the_controls_underneath() {
        gallery(|app| {
            app.focus_control(Some(THEME), Focus::Keyboard);
            let original = app.notes.0.len();
            app.delete();
            let r = app.toast.rect();
            let (x, y) = (r.right() - 25.0, r.y + r.h / 2.0);
            app.toolbar[DELETE].rect = r;
            app.list.set_rect(Rect::new(x - 8.0, y - 50.0, 200.0, 132.0));
            app.mouse(Event::Down(r.x + 4.0, y));
            app.mouse(Event::Up(r.x + 4.0, y));
            assert_eq!(app.focus, Some(THEME));
            assert_eq!(app.notes.0.len(), original - 1);
            assert!(app.deleted.is_some());
            app.mouse(Event::Down(x, y));
            app.mouse(Event::Up(x, y));
            assert!(app.deleted.is_none());
            assert_eq!(app.notes.0.len(), original);
            assert_eq!(app.list.selected(), Some(0));
            assert_eq!(app.focus, Some(THEME));
            assert_eq!(app.toolbar[THEME].focus, Focus::Keyboard);
            app.toolbar[DELETE].rect = r;
            app.mouse(Event::DoubleClick(x, y));
            app.mouse(Event::Up(x, y));
            assert_eq!(app.notes.0.len(), original);
            app.delete();
            app.mouse(Event::Down(x, y));
            app.mouse(Event::CaptureLost);
            app.mouse(Event::Up(x, y));
            assert_eq!(app.notes.0.len(), original - 1);
            app.mouse(Event::Down(x, y));
            app.mouse(Event::Up(26.0, 25.0));
            assert!(!app.palette_open && app.deleted.is_some());
        });
    }

    #[test]
    fn a_scrollbar_drag_can_cross_the_toast_and_end_there() {
        gallery(|app| {
            app.delete();
            let toast = app.toast.rect();
            let (x, y) = (toast.x + 5.0, toast.y + 8.0);
            app.bars[0].rect = Rect::new(toast.x, y - 100.0, Scrollbar::WIDTH, 150.0);
            app.mouse(Event::Down(x, y - 95.0));
            assert!(app.bars[0].dragging());
            app.mouse(Event::Move(x, y));
            assert!(app.bars[0].offset > 0.0);
            app.mouse(Event::Up(x, y));
            assert!(!app.bars[0].dragging());
            assert!(app.deleted.is_some());
        });
    }

    #[test]
    fn a_paint_message_reports_nonrecoverable_failures_and_retries_only_device_loss() {
        routed(|_, _, _| {
            for (first, second, expected, attempts) in [
                (E_OUTOFMEMORY, S_OK, E_OUTOFMEMORY, 1),
                (E_INVALIDARG, S_OK, E_INVALIDARG, 1),
                (D2DERR_RECREATE_TARGET, S_OK, S_OK, 2),
                (D2DERR_RECREATE_TARGET, E_FAIL, E_FAIL, 2),
                (D2DERR_RECREATE_TARGET, D2DERR_RECREATE_TARGET, D2DERR_RECREATE_TARGET, 2),
            ] {
                let mut calls = 0;
                let result = paint_window(|_| {
                    calls += 1;
                    if calls == 1 { first.ok() } else { second.ok() }
                }).unwrap();
                assert_eq!(calls, attempts);
                assert_eq!(result.err().map_or(S_OK, |e| e.code()), expected);
            }
        });
    }

    #[test]
    fn dpi_changes_do_not_activate_the_background_gallery() {
        routed(|hwnd, _, _| {
            let rect = RECT { left: 20, top: 25, right: 920, bottom: 725 };
            // SAFETY: this thread owns the hidden window and the suggested rectangle.
            unsafe {
                let active = GetActiveWindow();
                procedure(hwnd, WM_DPICHANGED, WPARAM(144 | (144 << 16)), LPARAM(std::ptr::from_ref(&rect) as isize));
                assert_eq!(with(|app| app.scale), Some(1.5));
                assert_eq!(GetActiveWindow(), active);
                let mut actual = RECT::default();
                GetWindowRect(hwnd, &mut actual).unwrap();
                assert_eq!(actual, rect);
            }
        });
    }

    #[test]
    fn wheel_screen_coordinates_are_routed_in_client_dips_only_to_the_hit_region() {
        use windows::Win32::Graphics::Gdi::ClientToScreen;
        routed(|hwnd, _, _| {
            // SAFETY: a hidden, owned window. Use negative screen positions and a non-unit scale.
            unsafe { SetWindowPos(hwnd, None, -1200, -800, 1280, 960, SWP_NOZORDER | SWP_NOACTIVATE) }.unwrap();
            with(|app| {
                app.scale = 1.5;
                app.layout();
            }).unwrap();
            let wheel = |x, y| {
                let mut at = POINT { x, y };
                // SAFETY: the point is live and the message uses signed 16-bit coordinates.
                unsafe {
                    assert!(ClientToScreen(hwnd, &mut at).as_bool());
                    let xy = at.x as u16 as u32 | ((at.y as u16 as u32) << 16);
                    procedure(hwnd, WM_MOUSEWHEEL, WPARAM(((-120i16) as u16 as usize) << 16), LPARAM(xy as isize));
                }
            };
            wheel(15, 15);
            wheel(795, 495);
            with(|app| {
                assert_eq!(app.bars[0].offset, 0.0);
                app.mouse(Event::Down(530.0, 330.0));
                app.mouse(Event::Up(530.0, 330.0));
                assert_eq!(app.list.selected(), Some(1));
            }).unwrap();
            wheel(795, 225);
            assert_eq!(with(|app| app.bars[0].offset), Some(60.0));
            with(App::open_palette).unwrap();
            wheel(795, 225);
            assert_eq!(with(|app| app.bars[0].offset), Some(60.0));
        });
    }

    #[test]
    fn keyboard_undo_restores_one_deletion_and_leaves_edit_shortcuts_alone() {
        routed(|hwnd, note, query| {
            let key = |hwnd, code: VIRTUAL_KEY, ctrl, repeat| {
                let msg = MSG {
                    hwnd, message: WM_KEYDOWN, wParam: WPARAM(code.0.into()),
                    lParam: LPARAM(if repeat { 1 << 30 } else { 0 }), ..Default::default()
                };
                take_key_with(&msg, false, ctrl, false)
            };
            let original = with(|app| app.notes.0.len()).unwrap();
            for _ in 0..=DELETE {
                assert!(key(hwnd, VK_TAB, false, false));
            }
            assert!(key(hwnd, VK_RETURN, false, false));
            assert_eq!(with(|app| app.notes.0.len()), Some(original - 1));
            for edit in [note, query] {
                assert!(!key(edit, VK_Z, true, false));
            }
            assert!(!key(hwnd, VK_Z, false, false));
            assert!(key(hwnd, VK_Z, true, true));
            assert_eq!(with(|app| app.notes.0.len()), Some(original - 1));
            assert!(key(hwnd, VK_Z, true, false));
            assert_eq!(with(|app| app.notes.0.len()), Some(original));
            assert!(!key(hwnd, VK_Z, true, false));
            with(|app| {
                app.delete();
                app.done("其他操作", false);
            }).unwrap();
            assert!(!key(hwnd, VK_Z, true, false));
        });
    }

    #[test]
    fn adding_a_note_and_both_card_actions_agree_for_mouse_and_keyboard() {
        use fast_ui::paint::Shape;
        gallery(|app| {
            let toolbar = app.toolbar.len();
            let original = app.notes.0.len();
            for (i, words) in [(0, "已重新載入"), (1, "保留了目前的版本")] {
                for keyboard in [false, true] {
                    let n = app.notes.0.len();
                    if keyboard {
                        app.focus_control(Some(ADD), Focus::Keyboard);
                        app.key(Key::Enter, false);
                    } else {
                        let r = app.toolbar[ADD].rect;
                        app.mouse(Event::Down(r.x + 5.0, r.y + 5.0));
                        app.mouse(Event::Up(r.x + 5.0, r.y + 5.0));
                    }
                    assert_eq!((app.notes.0.len(), app.list.selected()), (n + 1, Some(n)));
                    assert!(app.notes.0[..n].iter().all(|row| row.0 != app.notes.0[n].0));
                    if keyboard {
                        app.focus_control(Some(toolbar + i), Focus::Keyboard);
                        app.key(Key::Space, false);
                    } else {
                        let r = app.card.buttons[i].rect;
                        app.mouse(Event::Down(r.x + 5.0, r.y + 5.0));
                        app.mouse(Event::Up(r.x + 5.0, r.y + 5.0));
                    }
                    assert!(app.frame(Instant::now()).iter().any(|s| matches!(s, Shape::Text(t) if t.text == words)));
                }
            }
            assert_eq!(app.notes.0.len(), original + 4);
        });
    }

    #[test]
    fn only_plain_ctrl_p_opens_the_palette_and_reopening_keeps_the_query() {
        routed(|hwnd, note, query| {
            let press = |hwnd, shift, alt| {
                let key = MSG { hwnd, message: WM_KEYDOWN, wParam: WPARAM(VK_P.0.into()), ..Default::default() };
                take_key_with(&key, shift, true, alt)
            };
            for target in [hwnd, note] {
                assert!(!press(target, true, false));
                assert!(!press(target, false, true));
            }
            assert_eq!(with(|app| app.palette_open), Some(false));
            assert!(press(hwnd, false, false));
            // SAFETY: the test owns the live edit and the string is terminated.
            unsafe { SetWindowTextW(query, w!("會議室")) }.unwrap();
            with(|app| app.typed(query)).unwrap();
            assert!(press(query, false, false));
            assert_eq!(text_of(query).as_deref(), Some("會議室"));
            assert_eq!(with(|app| app.found.count()), Some(1));
            assert_eq!(unsafe { GetFocus() }, query);
        });
    }

    #[test]
    fn escape_restores_the_note_or_the_previous_control_and_focus_ring() {
        gallery(|app| {
            let count = app.toolbar.len() + app.card.buttons.len();
            for i in [THEME, app.toolbar.len(), count] {
                for focus in [Focus::Keyboard, Focus::Pointer] {
                    app.focus_control(Some(i), focus);
                    app.open_palette();
                    assert_eq!(app.focus, None);
                    assert!(app.dispatch_list(&Event::Key(Key::Escape)));
                    // SAFETY: the test owns the hidden windows on this thread.
                    assert_eq!(unsafe { GetFocus() }, app.hwnd);
                    assert_eq!(app.focus, Some(i));
                    let actual = app.toolbar.iter().chain(&app.card.buttons).nth(i).map_or(app.list.focus, |b| b.focus);
                    assert_eq!(actual, focus);
                }
            }
            app.edit_note();
            app.open_palette();
            app.open_palette();
            assert!(app.dispatch_list(&Event::Key(Key::Escape)));
            assert!(app.field.focused && app.focus.is_none() && !app.palette_open);
            assert_eq!(unsafe { GetFocus() }, app.note);
        });
    }

    #[test]
    fn the_command_input_can_request_its_edit_focus_again() {
        gallery(|app| {
            app.open_palette();
            app.palette.input.as_mut().unwrap().focused = false;
            // SAFETY: both windows belong to this test.
            let _ = unsafe { SetFocus(Some(app.hwnd)) };
            let r = app.palette.edit_rect().unwrap();
            app.mouse(Event::Down(r.x + 1.0, r.y + 1.0));
            assert!(app.palette_open && app.palette.input.as_ref().unwrap().focused);
            // SAFETY: no pointers.
            assert_eq!(unsafe { GetFocus() }, app.query);
        });
    }

    #[test]
    fn the_palette_hides_the_edit_and_clears_the_toolbar_hover_and_tip() {
        use fast_ui::paint::Shape;
        // Check WS_VISIBLE itself since the parent is hidden for the test.
        let shown = |edit| unsafe { GetWindowLongW(edit, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0 };
        gallery(|app| {
            // SAFETY: live EDIT and terminated text.
            unsafe { SetWindowTextW(app.note, w!("筆記")) }.unwrap();
            app.typed(app.note);
            assert!(shown(app.note));
            let r = app.toolbar[DELETE].rect;
            app.mouse(Event::Move(r.x + 1.0, r.y + 1.0));
            let later = Instant::now() + std::time::Duration::from_secs(1);
            assert!(app.tip.visible(later));
            app.open_palette();
            assert!(shown(app.query) && !shown(app.note));
            assert!(app.toolbar[DELETE].press.hover.is_none());
            assert!(!app.tip.visible(later));
            assert!(!app.frame(later).iter().any(|s| matches!(s, Shape::Text(t) if t.text.contains("可用滑鼠"))));
            app.close_lists();
            assert!(shown(app.note) && !shown(app.query));
            assert_eq!(app.field.value, "筆記");
        });
    }

    #[test]
    fn a_late_change_never_picks_from_a_stale_query_or_reopens_mentions() {
        gallery(|app| {
            app.open_palette();
            // SAFETY: the hidden edits are alive and the strings terminated.
            unsafe { SetWindowTextW(app.query, w!("📝")) }.unwrap();
            app.picked(true, 0);
            assert!(app.palette_open && app.found.0.is_empty() && !app.toast.is_open());
            unsafe { SetWindowTextW(app.note, w!("@王")) }.unwrap();
            set_caret(app.note, 2);
            app.typed(app.note);
            assert!(app.palette_open && !app.mention_open());
            unsafe { SetWindowTextW(app.query, w!("會議")) }.unwrap();
            app.typed(app.query);
            assert!(!app.found.0.is_empty());
            app.picked(true, 0);
            assert!(!app.palette_open && app.toast.is_open());
        });
    }

    #[test]
    fn a_double_click_on_either_list_does_not_press_a_button_below_it() {
        for palette in [true, false] {
            gallery(|app| {
                let (x, y) = if palette {
                    app.open_palette();
                    let r = app.palette.rect();
                    (r.x + 15.0, r.y + 60.0)
                } else {
                    app.edit_note();
                    // SAFETY: live EDIT and terminated text.
                    unsafe { SetWindowTextW(app.note, w!("@")) }.unwrap();
                    set_caret(app.note, 1);
                    app.typed(app.note);
                    let r = app.mention.rect();
                    (r.x + 15.0, r.y + 12.0)
                };
                let count = app.notes.0.len();
                app.mouse(Event::Down(x, y));
                app.mouse(Event::Up(x, y));
                assert!(!app.palette_open && !app.mention_open());
                if palette {
                    assert!(app.toast.is_open());
                } else {
                    assert!(app.field.value.ends_with(' '));
                }
                app.mouse(Event::CaptureLost);
                // Place the delete button at the same point after the list closes.
                app.toolbar[DELETE].rect = Rect::new(x - 1.0, y - 1.0, 80.0, HEIGHT);
                app.mouse(Event::DoubleClick(x, y));
                app.mouse(Event::Up(x, y));
                assert_eq!(app.notes.0.len(), count);
                app.mouse(Event::Down(x, y));
                app.mouse(Event::Up(x, y));
                assert_eq!(app.notes.0.len(), count - 1);
            });
        }
    }

    #[test]
    fn key_repeats_do_not_delete_another_note_or_block_text_and_navigation() {
        routed(|hwnd, note, _| {
            let key = |hwnd, code: VIRTUAL_KEY, repeat| MSG {
                hwnd,
                message: WM_KEYDOWN,
                wParam: WPARAM(code.0.into()),
                lParam: LPARAM(if repeat { 1 << 30 } else { 0 }),
                ..Default::default()
            };
            for code in [VK_RETURN, VK_SPACE] {
                let original = with(|app| {
                    app.focus_control(Some(DELETE), Focus::Keyboard);
                    app.notes.0.iter().map(|n| n.0).collect::<Vec<_>>()
                })
                .unwrap();
                assert!(take_key(&key(hwnd, code, false)));
                assert!(take_key(&key(hwnd, code, true)));
                with(|app| {
                    assert_eq!(app.notes.0.len(), original.len() - 1);
                    app.restore();
                    assert_eq!(app.notes.0.iter().map(|n| n.0).collect::<Vec<_>>(), original);
                    app.focus_control(Some(app.toolbar.len() + app.card.buttons.len()), Focus::Keyboard);
                })
                .unwrap();
                assert!(take_key(&key(hwnd, VK_DOWN, true)));
                assert_eq!(with(|app| app.list.selected()), Some(Some(1)));
                with(|app| app.list.select(0, &app.notes)).unwrap();
                assert!(!take_key(&key(note, VK_SPACE, true)));
            }
        });
    }

    #[test]
    fn rebuilding_notes_retires_the_old_undo() {
        gallery(|app| {
            app.notes.0.truncate(1);
            app.list.update(&app.notes);
            app.delete();
            assert!(app.notes.0.is_empty() && app.deleted.is_some() && app.toast.is_open());
            let action = app.list.event(&Event::Key(Key::Enter), &app.notes);
            assert_eq!(action, Some(ListAction::EmptyAction));
            app.listed(action);
            assert!(app.deleted.is_none() && !app.toast.is_open());
            app.restore();
            let ids = |s: Sample| s.0.into_iter().map(|n| n.0).collect::<Vec<_>>();
            assert_eq!(app.notes.0.iter().map(|n| n.0).collect::<Vec<_>>(), ids(notes()));
            assert!(!app.toast.is_open());
        });
    }

    #[test]
    fn tab_cycles_both_ways_through_the_note_and_returns_to_the_parent() {
        routed(|_, note, _| {
            with(|app| {
                let count = app.toolbar.len() + app.card.buttons.len() + 2;
                for back in [false, true] {
                    app.focus_control(Some(0), Focus::Keyboard);
                    let mut stops = Vec::new();
                    for _ in 0..count {
                        app.key(Key::Tab, back);
                        let stop = (app.field.focused, app.focus);
                        assert!(!stops.contains(&stop));
                        stops.push(stop);
                    }
                    assert!(stops.contains(&(true, None)));
                    assert_eq!(stops.last(), Some(&(false, Some(0))));
                }
                app.edit_note();
            })
            .unwrap();
            let tab = MSG { hwnd: note, message: WM_KEYDOWN, wParam: WPARAM(VK_TAB.0.into()), ..Default::default() };
            assert!(take_key(&tab));
            assert_eq!(with(|app| !app.field.focused && app.focus.is_some()), Some(true));
        });
    }

    #[test]
    fn losing_activation_closes_mentions_and_restores_the_edit_on_return() {
        routed(|hwnd, note, query| {
            with(|app| {
                app.edit_note();
                // SAFETY: live EDIT and terminated text.
                unsafe { SetWindowTextW(note, w!("@")) }.unwrap();
                set_caret(note, 1);
                app.typed(note);
                assert!(app.mention_open());
            })
            .unwrap();
            // SAFETY: synthetic messages contain only the hidden window's live handles.
            unsafe {
                procedure(hwnd, WM_ACTIVATE, WPARAM(WA_INACTIVE as usize), LPARAM(0));
                procedure(hwnd, WM_COMMAND, WPARAM((EN_KILLFOCUS as usize) << 16), LPARAM(note.0 as isize));
                assert_eq!(with(|app| app.field.focused || app.mention_open()), Some(false));
                procedure(hwnd, WM_SETFOCUS, WPARAM(0), LPARAM(0));
                assert_eq!(with(|app| app.field.focused && !app.mention_open()), Some(true));
                with(App::open_palette).unwrap();
                procedure(hwnd, WM_ACTIVATE, WPARAM(WA_INACTIVE as usize), LPARAM(0));
                let _ = SetFocus(Some(hwnd));
                procedure(hwnd, WM_SETFOCUS, WPARAM(0), LPARAM(0));
                assert_eq!(GetFocus(), query);
            }
        });
    }

    #[test]
    fn the_native_edit_covers_the_same_pixels_as_the_unfocused_text() {
        gallery(|app| {
            // SAFETY: live EDIT, terminated text and a writable RECT on this thread.
            unsafe { SetWindowTextW(app.note, w!("內容")) }.unwrap();
            app.typed(app.note);
            for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
                app.scale = scale;
                app.field.place(12.3, 7.1, 205.7, &app.renderer);
                let r = app.field.edit_rect();
                app.show(app.note, r);
                let mut actual = RECT::default();
                unsafe { GetClientRect(app.note, &mut actual) }.unwrap();
                let snapped = Painter::new(app.theme, scale, &app.renderer).snap(r);
                assert_eq!(actual.right, (snapped.w * scale).round() as i32);
                assert_eq!(actual.bottom, (snapped.h * scale).round() as i32);
            }
        });
    }

    #[test]
    fn edit_colors_are_available_during_a_synchronous_callback() {
        use windows::Win32::Graphics::Gdi::{GetBkMode, GetDC, ReleaseDC, SetBkMode, OPAQUE, TRANSPARENT};
        routed(|hwnd, note, _| {
            with(|app| {
                app.dark = true;
                app.retheme();
                // SAFETY: the matching ReleaseDC follows both synchronous calls.
                unsafe {
                    let dc = GetDC(Some(note));
                    let expected = app.style.colors(dc);
                    SetBkMode(dc, TRANSPARENT);
                    let actual = procedure(hwnd, WM_CTLCOLOREDIT, WPARAM(dc.0 as usize), LPARAM(note.0 as isize));
                    let mode = GetBkMode(dc);
                    ReleaseDC(Some(note), dc);
                    assert_eq!(mode, OPAQUE.0 as i32);
                    assert_ne!(expected.0 as isize, 0);
                    assert_eq!(actual.0, expected.0 as isize);
                }
            })
            .unwrap();
        });
    }

    #[test]
    fn undo_restores_a_note_after_a_completion_or_clear_and_overlong_picks_do_nothing() {
        const EM_SETLIMITTEXT: u32 = 0x00C5;
        const EM_CANUNDO: u32 = 0x00C6;
        const EM_UNDO: u32 = 0x00C7;
        gallery(|app| {
            app.edit_note();
            let note = app.note;
            let undo = |app: &mut App, expected: &str| {
                // SAFETY: these messages have no pointer arguments. The EDIT is alive.
                unsafe {
                    assert_ne!(SendMessageW(note, EM_CANUNDO, None, None).0, 0);
                    assert_ne!(SendMessageW(note, EM_UNDO, None, None).0, 0);
                }
                app.typed(note);
                assert_eq!(app.field.value, expected);
                assert_eq!(text_of(note).as_deref(), Some(expected));
            };
            for before in ["📝@", "📝@王"] {
                let full = format!("{before} 後文");
                let wide: Vec<_> = full.encode_utf16().chain([0]).collect();
                // SAFETY: the test owns the EDIT and the terminated buffer.
                unsafe { SetWindowTextW(note, PCWSTR(wide.as_ptr())) }.unwrap();
                set_caret(note, before.encode_utf16().count());
                app.typed(note);
                app.picked(false, 0);
                assert_ne!(app.field.value, full);
                undo(app, &full);
            }
            let b = app.field.button.as_ref().unwrap().rect;
            let now = Instant::now();
            app.controls(Event::Down(b.x + 1.0, b.y + 1.0), now);
            app.controls(Event::Up(b.x + 1.0, b.y + 1.0), now);
            assert_eq!(text_of(note).as_deref(), Some(""));
            undo(app, "📝@王 後文");
            // SAFETY: this sets the limit on our own control in UTF-16 units.
            unsafe { SendMessageW(note, EM_SETLIMITTEXT, Some(WPARAM(7)), None) };
            set_caret(note, 4);
            app.typed(note);
            app.picked(false, 0);
            assert_eq!(text_of(note).as_deref(), Some("📝@王 後文"));
            assert_eq!(caret_of(note), Some(4));
        });
    }

    #[test]
    fn a_mention_replaces_only_the_query_at_the_live_caret() {
        gallery(|app| {
            app.edit_note();
            for (prefix, tail) in [("", "A 確認"), ("📝@先前 ", " 確認 @王")] {
                let before = format!("{prefix}@王");
                let text: Vec<u16> = format!("{before}{tail}").encode_utf16().chain([0]).collect();
                // SAFETY: the test owns the EDIT and its terminated text buffer.
                unsafe { SetWindowTextW(app.note, PCWSTR(text.as_ptr())) }.unwrap();
                set_caret(app.note, before.encode_utf16().count());
                app.typed(app.note);
                assert_eq!(app.mention_results().count(), 3);
                app.picked(false, 1);
                let inserted = format!("{prefix}@王雅婷 ");
                assert_eq!(app.field.value, format!("{inserted}{tail}"));
                assert_eq!(caret_of(app.note), Some(inserted.encode_utf16().count()));
                assert_eq!(text_of(app.note).as_ref(), Some(&app.field.value));
                assert!(!app.mention_open());
            }
            // The caret can move without an EN_CHANGE. A stale pick must not
            // replace another mention or an active selection.
            for end in [2, 5] {
                unsafe { SetWindowTextW(app.note, w!("@王 @王")) }.unwrap();
                set_caret(app.note, 5);
                app.typed(app.note);
                assert!(app.mention_open());
                unsafe { SendMessageW(app.note, EM_SETSEL, Some(WPARAM(2)), Some(LPARAM(end))) };
                app.picked(false, 0);
                assert_eq!(text_of(app.note).as_deref(), Some("@王 @王"));
                assert_eq!(app.mention_open(), end == 2);
            }
            set_caret(app.note, 0);
            app.typed(app.note);
            assert!(!app.mention_open());
        });
    }

    #[test]
    fn a_mention_keeps_the_whole_note_including_a_surrogate_pair_across_the_old_limit() {
        gallery(|app| {
            let prefix = format!("{}📝{}", "a".repeat(254), "字".repeat(60));
            let text: Vec<u16> = format!("{prefix}@王").encode_utf16().chain([0]).collect();
            // SAFETY: text is terminated and alive during this synchronous call.
            unsafe { SetWindowTextW(app.note, PCWSTR(text.as_ptr())) }.unwrap();
            set_caret(app.note, text.len() - 1);
            app.typed(app.note);
            assert!(app.mention_open());
            app.picked(false, 0);
            assert_eq!(app.field.value, format!("{prefix}@{} ", people().0[0].1.text));
            assert_eq!(text_of(app.note).as_ref(), Some(&app.field.value));
            assert!(text_of(HWND::default()).is_none());

            // If a notification has not been processed yet, a stale pick must not
            // replace the newer edit text.
            unsafe { SetWindowTextW(app.note, w!("A@王")) }.unwrap();
            set_caret(app.note, 3);
            app.typed(app.note);
            unsafe { SetWindowTextW(app.note, w!("B@王")) }.unwrap();
            app.picked(false, 0);
            assert_eq!(text_of(app.note).as_deref(), Some("B@王"));
        });
    }

    #[test]
    fn both_edits_use_a_live_font_after_every_scale_change() {
        use windows::Win32::Graphics::Gdi::{GetObjectType, HGDIOBJ, OBJ_FONT};
        gallery(|app| {
            let font = |edit| {
                // SAFETY: a live edit control, no pointers.
                let handle = unsafe { SendMessageW(edit, WM_GETFONT, None, None) };
                let object = HGDIOBJ(handle.0 as *mut _);
                assert_eq!(unsafe { GetObjectType(object) }, OBJ_FONT.0 as u32);
                object
            };
            let mut previous = font(app.note);
            for dpi in [144, 96, 192, 0] {
                app.scale = dpi_scale(dpi);
                assert_eq!(app.scale, if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 });
                app.dark = !app.dark;
                app.retheme();
                let next = font(app.note);
                assert_eq!(next, font(app.query));
                assert_ne!(next, previous);
                previous = next;
            }
        });
    }

    #[test]
    fn clicking_outside_a_list_only_dismisses_it_and_pointer_focus_clears_the_old_ring() {
        gallery(|app| {
            let delete = app.toolbar[DELETE].rect;
            let (x, y) = (delete.x + 1.0, delete.y + 1.0);
            let count = app.notes.0.len();
            for press in [Event::Down(x, y), Event::DoubleClick(x, y)] {
                // Opening with a shortcut can interrupt a pointer press underneath.
                app.mouse(Event::Down(x, y));
                app.open_palette();
                assert!(!app.over_list(x, y));
                app.mouse(press);
                assert!(!app.palette_open && app.toolbar[DELETE].press.held.is_none());
                app.mouse(Event::Up(x, y));
                assert_eq!(app.notes.0.len(), count);
            }
            app.key(Key::Tab, false);
            assert_eq!(app.toolbar[0].focus, Focus::Keyboard);
            let r = app.card.buttons[0].rect;
            app.mouse(Event::Down(r.x + 1.0, r.y + 1.0));
            assert!(app.toolbar.iter().all(|b| b.focus == Focus::None));
            app.mouse(Event::Up(r.x + 1.0, r.y + 1.0));
            app.key(Key::Tab, false);
            assert!(app.card.buttons.iter().any(|b| b.focus == Focus::Keyboard));
            app.mouse(Event::Down(0.0, 0.0));
            assert!(app.card.buttons.iter().all(|b| b.focus == Focus::None));
        });
    }
}
