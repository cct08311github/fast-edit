use super::{outline_if_alike, Button, ButtonKind, Focus, Press, Scrollbar, Visual};
use crate::icons::{self, Icon};
use crate::input::{Event, Key};
use crate::paint::{Font, Painter, Rect, Text};
use crate::theme::{HEIGHT, RADIUS, SPACE};
use std::ops::Range;

/// Rows per wheel notch.
const WHEEL: f64 = 3.0;
/// Height of a row with a second line.
const TALL: f32 = 44.0;
/// Width of the button of an empty list.
const ACTION: f32 = 160.0;

/// What a row shows. The list asks only for rows on screen.
#[derive(Clone, Debug, Default)]
pub struct Row {
    /// The main text.
    pub text: String,
    /// Dimmer: after the main text, or under it in a list of two lines.
    pub detail: String,
    /// At the right, such as a shortcut or a date.
    pub trailing: String,
    /// Byte ranges of `text` that matched a search; shown bold and underlined.
    pub matched: Vec<Range<usize>>,
    /// Before the text.
    pub icon: Option<Icon>,
}

/// The data a list shows, held by the caller and asked for by index only as needed.
pub trait Items {
    /// How many there are.
    fn count(&self) -> usize;
    /// What stays the same for an item while others come and go around it.
    fn id(&self, index: usize) -> u64;
    /// How an item looks.
    fn row(&self, index: usize) -> Row;
    /// Whether an item can be chosen.
    fn enabled(&self, _index: usize) -> bool {
        true
    }
    /// Where the item with this id is now. Override it if a scan is too slow.
    fn position(&self, id: u64) -> Option<usize> {
        (0..self.count()).find(|&i| self.id(i) == id)
    }
}

/// What happened to a list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListAction {
    /// The item at this index was selected, by a click or a key.
    Selected(usize),
    /// Open the item at this index: a double click or Enter.
    Activated(usize),
    /// The button of the empty list was pressed.
    EmptyAction,
}

/// A list of any length with one item selected. Only rows on screen cost anything.
///
/// The selection belongs to an item, not to a place: call [`List::update`] whenever
/// the data change.
#[derive(Clone, Debug)]
pub struct List {
    /// Keyboard focus, set by the caller. A floating list is left without.
    pub focus: Focus,
    /// Words of guidance while there is nothing to show.
    empty: String,
    /// Offered under those words.
    action: Option<Button>,
    row_height: f32,
    rect: Rect,
    count: usize,
    /// Index and id.
    selected: Option<(usize, u64)>,
    /// By id.
    press: Press<u64>,
    /// Identity of the completed first click, independent of automatic selection.
    clicked: Option<u64>,
    bar: Scrollbar,
}

impl List {
    /// An empty list with rows of one line; `empty` is what it says without items.
    pub fn new(empty: &str) -> List {
        List {
            focus: Focus::None,
            empty: empty.into(),
            action: None,
            row_height: HEIGHT,
            rect: Rect::default(),
            count: 0,
            selected: None,
            press: Press::default(),
            clicked: None,
            bar: Scrollbar::default(),
        }
    }

    /// The same with rows of two lines, the detail under the text.
    pub fn two_line(empty: &str) -> List {
        List { row_height: TALL, ..List::new(empty) }
    }

    /// Puts a button under the words of the empty list.
    pub fn with_action(mut self, label: &str) -> List {
        self.action = Some(Button::new(label, ButtonKind::Normal));
        self
    }

    /// Height of one row.
    pub fn row_height(&self) -> f32 {
        self.row_height
    }

    /// Places the list.
    pub fn set_rect(&mut self, rect: Rect) {
        if rect == self.rect {
            return;
        }
        let keep = self.selected().filter(|i| rect.h > 0.0 && rect.h != self.rect.h && self.visible().contains(i));
        self.press.hover = None;
        self.rect = rect;
        self.layout();
        if let Some(i) = keep {
            self.reveal(i);
        }
    }

    /// Where the list is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    fn layout(&mut self) {
        let r = self.rect;
        let w = Scrollbar::WIDTH.min(r.w);
        self.bar.rect = Rect::new(r.right() - w, r.y, w, r.h);
        self.bar.content = self.count as f64 * f64::from(self.row_height);
        self.bar.view = f64::from(r.h);
        self.bar.scroll_to(self.bar.offset);
        if self.bar.thumb().is_none() {
            self.bar.event(&Event::CaptureLost);
            self.bar.event(&Event::Leave);
        }
        if let Some(b) = &mut self.action {
            let width = ACTION.min(r.w);
            let y = r.y + 2.0 * SPACE + HEIGHT;
            b.rect = Rect::new(r.x + ((r.w - width) / 2.0).floor(), y, width, HEIGHT.min(r.bottom() - y));
        }
    }

    fn reveal(&mut self, index: usize) {
        let h = f64::from(self.row_height);
        let top = index as f64 * h;
        // In a list lower than a row, its top wins.
        let before = self.bar.offset;
        self.bar.scroll_to(self.bar.offset.max(top + h - self.bar.view).min(top));
        if self.bar.offset != before {
            self.press.hover = None;
        }
    }

    /// Forgets selection and scrolling: for a list opened again or given other data.
    pub fn reset(&mut self) {
        (self.count, self.selected, self.press, self.clicked) = (0, None, Press::default(), None);
        if let Some(b) = &mut self.action {
            b.press = Press::default();
        }
        self.bar = Scrollbar::default();
        self.layout();
    }

    /// Takes changed data. The selected item stays selected wherever it now is; if it
    /// has gone, the first that can be chosen is.
    pub fn update(&mut self, items: &dyn Items) {
        // Capture visibility before a changed count can clamp the scroll offset.
        let previous = self.selected;
        let follow = self.selected().is_none_or(|i| self.visible().contains(&i));
        self.count = items.count();
        self.press.hover = None;
        if self.count == 0 {
            self.press.held = None;
        } else if let Some(b) = &mut self.action {
            b.press = Press::default();
        }
        self.layout();
        let current = previous.and_then(|(_, id)| items.position(id)).filter(|&i| i < self.count && items.enabled(i));
        if current.is_none() {
            self.clicked = None;
            if follow {
                self.bar.scroll_to(0.0);
            }
        }
        let index = current.or_else(|| self.scan(items, 0, false));
        self.selected = index.map(|i| (i, items.id(i)));
        if let Some(i) = index.filter(|_| follow && previous != self.selected) {
            self.reveal(i);
        }
    }

    /// The index of the selected item.
    pub fn selected(&self) -> Option<usize> {
        self.selected.map(|s| s.0)
    }

    /// Selects an item and scrolls it into sight; one that is not there is ignored.
    pub fn select(&mut self, index: usize, items: &dyn Items) {
        if index < self.count && index < items.count() && items.enabled(index) {
            self.clicked = None;
            self.selected = Some((index, items.id(index)));
            self.reveal(index);
        }
    }

    /// The first enabled item from `from` on, or with `back` from there towards the start.
    fn scan(&self, items: &dyn Items, from: usize, back: bool) -> Option<usize> {
        // The source may have shrunk since the last update.
        let count = self.count.min(items.count());
        if back {
            (0..count.min(from.saturating_add(1))).rev().find(|&i| items.enabled(i))
        } else {
            (from..count).find(|&i| items.enabled(i))
        }
    }

    /// The rows that show, wholly or in part.
    fn visible(&self) -> Range<usize> {
        if self.bar.view <= 0.0 {
            return 0..0;
        }
        let h = f64::from(self.row_height);
        let first = (self.bar.offset / h) as usize;
        let end = ((self.bar.offset + self.bar.view) / h).ceil() as usize;
        first.min(self.count)..end.min(self.count)
    }

    fn row_rect(&self, index: usize) -> Rect {
        let y = (index as f64 * f64::from(self.row_height) - self.bar.offset) as f32;
        let w = self.rect.w - if self.bar.needed() { Scrollbar::WIDTH } else { 0.0 };
        Rect::new(self.rect.x, self.rect.y + y, w, self.row_height)
    }

    pub(super) fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        if !self.rect.contains(x, y) || (self.bar.needed() && x >= self.bar.rect.x) {
            return None;
        }
        let row = ((f64::from(y - self.rect.y) + self.bar.offset) / f64::from(self.row_height)) as usize;
        (row < self.count).then_some(row)
    }

    /// The enabled item at a point.
    fn item_at(&self, x: f32, y: f32, items: &dyn Items) -> Option<usize> {
        self.row_at(x, y).filter(|&i| i < items.count() && items.enabled(i))
    }

    fn key(&mut self, key: Key, items: &dyn Items) -> Option<ListAction> {
        let (at, id) = self.selected?;
        let page = ((self.bar.view / f64::from(self.row_height)) as usize).max(1);
        let to = match key {
            // Never an item other than the one that is shown as selected.
            Key::Enter => {
                let same = at < items.count() && items.id(at) == id && items.enabled(at);
                return same.then_some(ListAction::Activated(at));
            }
            Key::Up => at.checked_sub(1).and_then(|i| self.scan(items, i, true)),
            Key::Down => self.scan(items, at + 1, false),
            Key::Home => self.scan(items, 0, false),
            Key::End => self.scan(items, usize::MAX, true),
            Key::PageUp => {
                let i = at.saturating_sub(page);
                self.scan(items, i, true).or_else(|| self.scan(items, i, false))
            }
            Key::PageDown => {
                let last = self.count.min(items.count()).checked_sub(1)?;
                let i = at.saturating_add(page).min(last);
                self.scan(items, i, false).or_else(|| self.scan(items, i, true))
            }
            Key::Tab | Key::Space | Key::Escape => return None,
        };
        // At an end, stay, but bring the selection back into sight.
        let Some(to) = to.filter(|&to| to != at) else {
            if at < items.count() {
                self.reveal(at);
            }
            return None;
        };
        self.select(to, items);
        Some(ListAction::Selected(to))
    }

    /// Follows the mouse, the wheel and the keys.
    pub fn event(&mut self, event: &Event, items: &dyn Items) -> Option<ListAction> {
        // CaptureLost follows even a successful release on Windows. Preserve that
        // first click until a new press, a key, or the second click consumes it.
        if matches!(event, Event::Down(..) | Event::Key(_)) {
            self.clicked = None;
        }
        match *event {
            Event::Key(_) if self.focus == Focus::Pointer => self.focus = Focus::Keyboard,
            Event::Down(x, y) | Event::DoubleClick(x, y)
                if self.rect.contains(x, y) && self.focus == Focus::Keyboard =>
            {
                self.focus = Focus::Pointer;
            }
            _ => {}
        }
        if self.count == 0 {
            let button = self.action.as_mut()?;
            return button.event(event).then_some(ListAction::EmptyAction);
        }
        match *event {
            Event::Key(key) => return self.key(key, items),
            Event::Wheel(notches) => {
                let by = f64::from(notches) * WHEEL * f64::from(self.row_height);
                self.bar.scroll_to(self.bar.offset + by);
                // What is under the pointer has changed; the next move says what it is.
                self.press.hover = None;
                return None;
            }
            _ => {}
        }
        let was_dragging = self.bar.dragging();
        self.bar.event(event);
        if was_dragging || self.bar.dragging() {
            self.press = Press::default();
            return None;
        }
        if let Event::DoubleClick(x, y) = *event {
            let first = self.clicked.take();
            let index = self.item_at(x, y, items)?;
            if first == Some(items.id(index)) {
                self.select(index, items);
                return Some(ListAction::Activated(index));
            }
            // A different row under the pointer starts a new single click.
        }
        let mut press = self.press;
        let clicked = press.pointer(event, |x, y| self.item_at(x, y, items).map(|i| items.id(i)));
        self.press = press;
        let index = items.position(clicked?)?;
        self.select(index, items);
        self.clicked = clicked;
        Some(ListAction::Selected(index))
    }

    /// Draws the rows on screen, or the guidance of an empty list.
    pub fn paint(&self, p: &mut Painter, items: &dyn Items) {
        let t = p.theme;
        p.fill(self.rect, 0.0, t.surface);
        p.clip(self.rect, |p| {
            if self.count == 0 {
                let r = self.rect;
                let words = Rect::new(r.x + 2.0 * SPACE, r.y, r.w - 4.0 * SPACE, HEIGHT.min(r.h));
                p.text(Text::new(words, &self.empty, Font::Body, t.text_dim).centered());
                if let Some(mut b) = self.action.clone() {
                    b.focus = self.focus;
                    b.paint(p);
                }
                return;
            }
            for i in self.visible() {
                if i < items.count() {
                    self.paint_row(p, i, items);
                }
            }
            self.bar.paint(p);
        });
    }

    fn paint_row(&self, p: &mut Painter, i: usize, items: &dyn Items) {
        let t = p.theme;
        let r = self.row_rect(i);
        let row = items.row(i);
        let (id, enabled) = (items.id(i), items.enabled(i));
        let selected = self.selected.is_some_and(|s| s.1 == id);
        if selected {
            p.fill(r, RADIUS, t.selected);
            // A bar as well as a colour marks the selection.
            let color = if t.accent == t.selected { t.on_selected } else { t.accent };
            p.mark(Rect::new(r.x + 2.0, r.y + 6.0, 3.0, r.h - 12.0), 1.5, color);
            if self.focus == Focus::Keyboard {
                // Inside the selection, which is what it has to stand out from.
                p.frame(r.inset(1.0), RADIUS - 1.0, 2.0, color);
            }
        } else {
            let visual = self.press.visual(id, !enabled);
            let fill = match visual {
                Visual::Hover => Some(t.hover),
                Visual::Pressed => Some(t.pressed),
                Visual::Normal | Visual::Disabled => None,
            };
            if let Some(fill) = fill {
                p.fill(r, RADIUS, fill);
                outline_if_alike(p, r, visual, fill, t.surface, t.accent);
            }
        }
        let (ink, dim) = match () {
            _ if selected => (t.on_selected, t.on_selected),
            _ if !enabled => (t.text_disabled, t.text_disabled),
            _ => (t.text, t.text_dim),
        };
        let tall = self.row_height >= TALL;
        // The first line: in a tall row, above the middle.
        let top = if tall { Rect::new(r.x, r.y + 3.0, r.w, Font::Body.line()) } else { r };
        let mut x = r.x + 3.0 * SPACE;
        if let Some(icon) = row.icon {
            p.icon(Rect::new(x, r.y, icons::SIZE, r.h), icon, dim);
            x += icons::SIZE + 2.0 * SPACE;
        }
        let mut end = r.right() - 2.0 * SPACE;
        if !row.trailing.is_empty() {
            let w = p.measure(&row.trailing, Font::Small, None).0.ceil().min((end - x).max(0.0) * 0.5);
            p.text(Text::new(Rect::new(end - w, top.y, w, top.h), &row.trailing, Font::Small, dim).end());
            end -= w + 3.0 * SPACE;
        }
        let mut title = Text::new(Rect::new(x, top.y, end - x, top.h), &row.text, Font::Body, ink).marked(&row.matched);
        if tall {
            p.text(title);
            let under = Rect::new(x, top.bottom(), r.right() - 2.0 * SPACE - x, Font::Small.line());
            p.text(Text::new(under, &row.detail, Font::Small, dim));
            return;
        }
        if !row.detail.is_empty() {
            let width = p.text_width(&title).ceil();
            let after = x + width + 3.0 * SPACE;
            // Leave the title the full row when the detail would be too short.
            if width >= 0.0 && end - after >= 6.0 * SPACE {
                title.rect.w = width + SPACE;
                p.text(title);
                p.text(Text::new(Rect::new(after, r.y, end - after, r.h), &row.detail, Font::Small, dim));
                return;
            }
        }
        p.text(title);
    }
}

#[cfg(test)]
pub(crate) mod tests;
