use super::{outline_if_alike, Press, Scrollbar, Visual};
use crate::icons::{self, Icon};
use crate::input::{Event, Key};
use crate::paint::{Font, Painter, Rect, Text};
use crate::theme::{HEIGHT, RADIUS, SPACE};
use std::ops::Range;

/// Rows per wheel notch.
const WHEEL: f64 = 3.0;
/// Around the rows.
const PAD: f32 = SPACE;
/// The part of a panel that holds the input box.
const INPUT: f32 = HEIGHT + 4.0 * SPACE;

/// What a row shows. The list asks only for rows on screen.
#[derive(Clone, Debug, Default)]
pub struct Row {
    /// The main text.
    pub text: String,
    /// Shown dimmer after it.
    pub detail: String,
    /// The shortcut, at the right.
    pub shortcut: String,
    /// Byte ranges of `text` that matched what was typed; shown bold and underlined.
    pub matched: Vec<Range<usize>>,
    /// Before the text.
    pub icon: Option<Icon>,
}

/// The results a [`CommandList`] shows, asked for only as needed.
pub trait Items {
    /// How many there are.
    fn count(&self) -> usize;
    /// What stays the same for an item while results change around it.
    fn id(&self, index: usize) -> u64;
    /// How an item looks.
    fn row(&self, index: usize) -> Row;
    /// Whether an item can be picked.
    fn enabled(&self, _index: usize) -> bool {
        true
    }
    /// Where the item with this id is now. Override it if a scan is too slow.
    fn position(&self, id: u64) -> Option<usize> {
        (0..self.count()).find(|&i| self.id(i) == id)
    }
}

/// The input box above the results. The caller puts a system edit control on
/// [`CommandList::edit_rect`], so that input methods work as usual.
#[derive(Clone, Debug, Default)]
pub struct SearchInput {
    /// Shown while the box is empty and no edit control is.
    pub placeholder: String,
    /// A copy of what the edit control holds.
    pub value: String,
    /// Whether the edit control is shown and has the focus.
    pub focused: bool,
}

/// What happened to a command list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ListAction {
    /// The item at this index was chosen: clicked, Enter or Tab.
    Picked(usize),
    /// Escape.
    Dismissed,
}

/// A panel of results with one selected: with an input box, a command bar in the middle
/// of the window; without, a list floating by a text caret that takes no focus — the
/// caller keeps the keyboard and passes on Up, Down, Enter, Tab and Escape.
///
/// The selection belongs to an item, not to a place: call [`CommandList::update`]
/// whenever the results change.
#[derive(Clone, Debug, Default)]
pub struct CommandList {
    /// The input box, for a command bar.
    pub input: Option<SearchInput>,
    /// Said when there are no results.
    pub empty: String,
    rect: Rect,
    count: usize,
    /// Index and id.
    selected: Option<(usize, u64)>,
    /// By id.
    press: Press<u64>,
    bar: Scrollbar,
}

impl CommandList {
    /// An empty list; `empty` is what it says without results.
    pub fn new(empty: &str) -> CommandList {
        CommandList { empty: empty.into(), ..CommandList::default() }
    }

    fn head(&self) -> f32 {
        if self.input.is_some() {
            INPUT
        } else {
            0.0
        }
    }

    /// The height that shows `count` results, `most` rows at the most.
    pub fn height(&self, count: usize, most: usize) -> f32 {
        self.head() + count.min(most).max(1) as f32 * HEIGHT + 2.0 * PAD
    }

    /// Places the panel.
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
        self.layout();
        if let Some((i, _)) = self.selected {
            self.reveal(i);
        }
    }

    /// Where the panel is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// The input box's frame.
    fn box_rect(&self) -> Rect {
        Rect::new(self.rect.x + 2.0 * SPACE, self.rect.y + 2.0 * SPACE, self.rect.w - 4.0 * SPACE, HEIGHT)
    }

    /// Where the edit control goes; `None` without an input box.
    pub fn edit_rect(&self) -> Option<Rect> {
        self.input.as_ref()?;
        let b = self.box_rect();
        let left = 3.0 * SPACE + icons::SIZE;
        let h = Font::Body.line();
        Some(Rect::new(b.x + left, b.y + (b.h - h) / 2.0, b.w - left - 2.0 * SPACE, h))
    }

    /// The area of the rows.
    fn view(&self) -> Rect {
        let r = self.rect;
        Rect::new(r.x + PAD, r.y + self.head() + PAD, r.w - 2.0 * PAD, r.h - self.head() - 2.0 * PAD)
    }

    fn layout(&mut self) {
        let v = self.view();
        let w = Scrollbar::WIDTH.min(v.w);
        self.bar.rect = Rect::new(v.right() - w, v.y, w, v.h);
        self.bar.content = self.count as f64 * f64::from(HEIGHT);
        self.bar.view = f64::from(v.h);
        self.bar.scroll_to(self.bar.offset);
    }

    fn reveal(&mut self, index: usize) {
        let top = index as f64 * f64::from(HEIGHT);
        let below = top + f64::from(HEIGHT) - self.bar.view;
        // In a list lower than a row, its top wins.
        self.bar.scroll_to(self.bar.offset.max(below).min(top));
    }

    /// Forgets the selection, so that the next update starts from the top: for a list
    /// that is opened again.
    pub fn reset(&mut self) {
        (self.count, self.selected, self.press) = (0, None, Press::default());
        self.bar = Scrollbar::default();
        self.layout();
    }

    /// Takes new results. The selected item stays selected wherever it now is; if it
    /// has gone, the first that can be picked is.
    pub fn update(&mut self, items: &dyn Items) {
        self.count = items.count();
        self.layout();
        let kept = self.selected.and_then(|(_, id)| items.position(id)).filter(|&i| items.enabled(i));
        match kept {
            Some(i) => self.choose(i, items),
            None => {
                self.selected = None;
                self.bar.scroll_to(0.0);
                if let Some(i) = self.scan(items, 0, false) {
                    self.choose(i, items);
                }
            }
        }
    }

    /// The index of the selected item.
    pub fn selected(&self) -> Option<usize> {
        self.selected.map(|s| s.0)
    }

    fn choose(&mut self, index: usize, items: &dyn Items) {
        self.selected = Some((index, items.id(index)));
        self.reveal(index);
    }

    /// The first enabled item from `from` on, or with `back` from there towards the start.
    fn scan(&self, items: &dyn Items, from: usize, back: bool) -> Option<usize> {
        if back {
            (0..self.count.min(from.saturating_add(1))).rev().find(|&i| items.enabled(i))
        } else {
            (from..self.count).find(|&i| items.enabled(i))
        }
    }

    /// The rows that show, wholly or in part.
    fn visible(&self) -> Range<usize> {
        if self.bar.view <= 0.0 {
            return 0..0;
        }
        let h = f64::from(HEIGHT);
        let first = (self.bar.offset / h) as usize;
        let end = ((self.bar.offset + self.bar.view) / h).ceil() as usize;
        first.min(self.count)..end.min(self.count)
    }

    fn row_rect(&self, index: usize) -> Rect {
        let v = self.view();
        let y = (index as f64 * f64::from(HEIGHT) - self.bar.offset) as f32;
        let w = v.w - if self.bar.needed() { Scrollbar::WIDTH } else { 0.0 };
        Rect::new(v.x, v.y + y, w, HEIGHT)
    }

    fn row_at(&self, x: f32, y: f32) -> Option<usize> {
        let v = self.view();
        if !v.contains(x, y) || (self.bar.needed() && x >= self.bar.rect.x) {
            return None;
        }
        let row = ((f64::from(y - v.y) + self.bar.offset) / f64::from(HEIGHT)) as usize;
        (row < self.count).then_some(row)
    }

    fn key(&mut self, key: Key, items: &dyn Items) -> Option<ListAction> {
        if key == Key::Escape {
            return Some(ListAction::Dismissed);
        }
        let (at, id) = self.selected?;
        let page = ((self.bar.view / f64::from(HEIGHT)) as usize).max(1);
        let to = match key {
            // Never an item other than the one that is shown as selected.
            Key::Enter | Key::Tab => {
                return (at < items.count() && items.id(at) == id && items.enabled(at)).then_some(ListAction::Picked(at))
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
                let i = at.saturating_add(page).min(self.count.saturating_sub(1));
                self.scan(items, i, false).or_else(|| self.scan(items, i, true))
            }
            Key::Space | Key::Escape => None,
        };
        // At an end, stay, but bring the selection back into sight.
        match to {
            Some(i) => self.choose(i, items),
            None => self.reveal(at),
        }
        None
    }

    /// Follows the mouse, the wheel and the keys.
    pub fn event(&mut self, event: &Event, items: &dyn Items) -> Option<ListAction> {
        match *event {
            Event::Key(key) => return self.key(key, items),
            Event::Wheel(notches) => {
                self.bar.scroll_to(self.bar.offset + f64::from(notches) * WHEEL * f64::from(HEIGHT));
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
        let mut press = self.press;
        let clicked = press.pointer(event, |x, y| self.row_at(x, y).filter(|&i| items.enabled(i)).map(|i| items.id(i)));
        self.press = press;
        let index = items.position(clicked?)?;
        self.choose(index, items);
        Some(ListAction::Picked(index))
    }

    /// Draws the panel and the rows on screen.
    pub fn paint(&self, p: &mut Painter, items: &dyn Items) {
        let t = p.theme;
        p.fill(self.rect, RADIUS, t.surface);
        p.frame(self.rect, RADIUS, 1.0, t.border);
        p.clip(self.rect.inset(1.0), |p| {
            self.paint_input(p);
            let v = self.view();
            if self.count == 0 {
                let r = Rect::new(v.x + 2.0 * SPACE, v.y, v.w - 4.0 * SPACE, HEIGHT.min(v.h));
                p.text(Text::new(r, &self.empty, Font::Body, t.text_dim).centered());
                return;
            }
            p.clip(v, |p| {
                for i in self.visible() {
                    if i < items.count() {
                        self.paint_row(p, i, items);
                    }
                }
                self.bar.paint(p);
            });
        });
    }

    fn paint_input(&self, p: &mut Painter) {
        let Some(input) = &self.input else { return };
        let t = p.theme;
        let b = self.box_rect();
        p.fill(b, RADIUS, t.control);
        let (width, edge) = if input.focused { (2.0, t.accent) } else { (1.0, t.border) };
        p.frame(b, RADIUS, width, edge);
        p.icon(Rect::new(b.x + 2.0 * SPACE, b.y, icons::SIZE, b.h), Icon::Search, t.text_dim);
        if let (false, Some(r)) = (input.focused, self.edit_rect()) {
            let (words, ink) =
                if input.value.is_empty() { (&input.placeholder, t.text_dim) } else { (&input.value, t.text) };
            p.text(Text::new(r, words, Font::Body, ink));
        }
        p.hairline(self.rect.x + 1.0, self.rect.y + INPUT - 1.0, self.rect.w - 2.0);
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
            _ if !enabled && !selected => (t.text_disabled, t.text_disabled),
            _ if selected => (t.on_selected, t.on_selected),
            _ => (t.text, t.text_dim),
        };
        let mut x = r.x + 3.0 * SPACE;
        if let Some(icon) = row.icon {
            p.icon(Rect::new(x, r.y, icons::SIZE, r.h), icon, dim);
            x += icons::SIZE + 2.0 * SPACE;
        }
        let mut end = r.right() - 2.0 * SPACE;
        if !row.shortcut.is_empty() {
            let w = p.measure(&row.shortcut, Font::Small, None).0.ceil().min((end - x).max(0.0) * 0.5);
            p.text(Text::new(Rect::new(end - w, r.y, w, r.h), &row.shortcut, Font::Small, dim).end());
            end -= w + 3.0 * SPACE;
        }
        let words = p.measure(&row.text, Font::Body, None).0.ceil();
        p.text(Text::new(Rect::new(x, r.y, end - x, r.h), &row.text, Font::Body, ink).marked(&row.matched));
        let after = x + words + 3.0 * SPACE;
        // A detail cut to a few letters says nothing.
        if end - after >= 6.0 * SPACE {
            p.text(Text::new(Rect::new(after, r.y, end - after, r.h), &row.detail, Font::Small, dim));
        }
    }
}

#[cfg(test)]
mod tests;
