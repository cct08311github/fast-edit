use super::{Field, FieldAction, Items, List, ListAction};
use crate::icons::Icon;
use crate::input::{Event, Key, WheelStep};
use crate::paint::{Painter, Rect};
use crate::theme::{CONTROL, CORNER, GAP, ROW};

/// Around the rows.
const PAD: f32 = GAP;
/// The part of a panel that holds the input box.
const INPUT: f32 = CONTROL + 4.0 * GAP;

/// What happened to a command list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum CommandAction {
    /// The item at this index was chosen: clicked, Enter or Tab.
    Picked(usize, u64),
    /// Escape.
    Dismissed,
    /// The button in the input box was pressed.
    InputButton,
}

/// A [`List`] in a panel of its own, where choosing is one click or key. With an input
/// box it is a command bar in the middle of the window; without, a list floating by a
/// text caret that takes no focus — the caller keeps the keyboard and passes on Up,
/// Down, Enter, Tab and Escape.
#[derive(Clone, Debug)]
pub struct CommandList {
    /// The input box, for a command bar. Its label and error message are not shown.
    pub input: Option<Field>,
    rect: Rect,
    list: List,
}

impl CommandList {
    /// A floating list; `empty` is what it says without results.
    pub fn new(empty: &str) -> CommandList {
        CommandList { input: None, rect: Rect::default(), list: List::new(empty) }
    }

    /// A command bar with an input box.
    pub fn with_input(empty: &str, placeholder: &str) -> CommandList {
        let mut input = Field::new(placeholder);
        input.icon = Some(Icon::Search);
        CommandList { input: Some(input), ..CommandList::new(empty) }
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
        self.head() + count.min(most).max(1) as f32 * ROW + 2.0 * PAD
    }

    /// Places the panel.
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
        let head = self.head();
        if let Some(input) = &mut self.input {
            input.place_box(Rect::new(rect.x + 2.0 * GAP, rect.y + 2.0 * GAP, rect.w - 4.0 * GAP, CONTROL));
        }
        let rows = Rect::new(rect.x + PAD, rect.y + head + PAD, rect.w - 2.0 * PAD, rect.h - head - 2.0 * PAD);
        self.list.set_rect(rows);
    }

    /// Where the panel is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Where the edit control goes; `None` without an input box.
    pub fn edit_rect(&self) -> Option<Rect> {
        self.input.as_ref().map(Field::edit_rect)
    }

    /// Changes what it says without results.
    pub fn set_empty(&mut self, words: &str) {
        self.list.set_empty(words, None);
    }

    /// What a notch of the wheel moves.
    pub fn set_wheel(&mut self, step: WheelStep) {
        self.list.wheel = step;
    }

    /// See [`List::reset`].
    pub fn reset(&mut self) {
        self.list.reset();
    }

    /// See [`List::update`].
    pub fn update(&mut self, items: &dyn Items) {
        self.list.update(items);
    }

    /// The index of the selected result.
    pub fn selected(&self) -> Option<usize> {
        self.list.selected()
    }

    /// The id of the selected result.
    pub fn selected_id(&self) -> Option<u64> {
        self.list.selected_id()
    }

    /// Follows the mouse, the wheel and the keys.
    ///
    /// A double click is swallowed: the first click has picked. The caller that closed
    /// the panel on that click has to swallow the rest of the same clicks itself.
    pub fn event(&mut self, event: &Event, items: &dyn Items) -> Option<CommandAction> {
        if !event.is_finite() {
            return None;
        }
        if let Some(input) = &mut self.input {
            if input.event(event) == Some(FieldAction::Button) {
                return Some(CommandAction::InputButton);
            }
        }
        let action = match *event {
            Event::Key(Key::Escape) => return Some(CommandAction::Dismissed),
            Event::Key(Key::Tab) => self.list.event(&Event::Key(Key::Enter), items),
            // Nothing stays held, so the release after it picks nothing again. On the
            // scrollbar it is one more press.
            Event::DoubleClick(x, y) if !self.list.on_bar(x, y) => {
                self.list.cancel_press();
                return None;
            }
            _ => self.list.event(event, items),
        };
        match action? {
            ListAction::Activated(i, id) => Some(CommandAction::Picked(i, id)),
            // A key only moves the selection; a click picks.
            ListAction::Selected(i, id) => (!matches!(event, Event::Key(_))).then_some(CommandAction::Picked(i, id)),
            ListAction::EmptyAction => None,
        }
    }

    /// Draws the panel, the input box and the rows on screen.
    pub fn paint(&mut self, p: &mut Painter, items: &dyn Items) {
        let t = p.theme;
        p.fill(self.rect, CORNER, t.surface);
        p.clip(self.rect, |p| {
            if let Some(input) = &self.input {
                input.paint(p);
                p.hairline(self.rect.x, self.rect.y + INPUT - 1.0, self.rect.w);
            }
            self.list.paint(p, items);
        });
        p.frame(self.rect, CORNER, 1.0, t.border);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::list::tests::ids;

    #[test]
    fn one_click_or_key_picks() {
        let items = ids(10);
        let mut l = CommandList::new("找不到");
        l.set_rect(Rect::new(0.0, 0.0, 300.0, l.height(10, 8)));
        l.update(&items);
        let key = |l: &mut CommandList, k| l.event(&Event::Key(k), &items);
        assert_eq!(key(&mut l, Key::Down), None);
        assert_eq!(key(&mut l, Key::Enter), Some(CommandAction::Picked(1, items.id(1))));
        assert_eq!(key(&mut l, Key::Tab), Some(CommandAction::Picked(1, items.id(1))));
        assert_eq!(key(&mut l, Key::Escape), Some(CommandAction::Dismissed));
        let (x, y) = (20.0, PAD + 2.5 * ROW);
        assert_eq!(l.event(&Event::Down(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), Some(CommandAction::Picked(2, items.id(2))));
        // A double click: down, up, double click, up.
        assert_eq!(l.event(&Event::DoubleClick(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), None);
        assert_eq!(l.selected(), Some(2));
    }

    #[test]
    fn the_height_and_the_input_box() {
        let l = CommandList::new("");
        assert_eq!((l.height(0, 8), l.height(3, 8), l.height(50, 8)), (36.0, 92.0, 232.0));
        assert_eq!(l.edit_rect(), None);
        let mut l = CommandList::with_input("", "輸入檔名");
        assert_eq!(l.height(0, 8), 36.0 + INPUT);
        l.set_rect(Rect::new(0.0, 0.0, 400.0, l.height(3, 8)));
        let edit = l.edit_rect().unwrap();
        assert!(edit.y >= 8.0 && edit.bottom() <= 36.0 && edit.w > 300.0);
        l.update(&ids(3));
        assert_eq!(l.selected(), Some(0));
    }
}
