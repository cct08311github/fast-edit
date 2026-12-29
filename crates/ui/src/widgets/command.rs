use super::{Field, FieldAction, Items, List, ListAction};
use crate::icons::Icon;
use crate::input::{Event, Key};
use crate::paint::{Painter, Rect};
use crate::theme::{HEIGHT, RADIUS, SPACE};

/// Around the rows.
const PAD: f32 = SPACE;
/// The part of a panel that holds the input box.
const INPUT: f32 = HEIGHT + 4.0 * SPACE;

/// What happened to a command list.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CommandAction {
    /// The item at this index was chosen: clicked, Enter or Tab.
    Picked(usize),
    /// Escape.
    Dismissed,
    /// Show the input control and give it keyboard focus.
    InputFocus,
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
        self.head() + count.min(most).max(1) as f32 * HEIGHT + 2.0 * PAD
    }

    /// Places the panel.
    pub fn set_rect(&mut self, rect: Rect) {
        self.rect = rect;
        let head = self.head();
        if let Some(input) = &mut self.input {
            input.place_box(Rect::new(rect.x + 2.0 * SPACE, rect.y + 2.0 * SPACE, rect.w - 4.0 * SPACE, HEIGHT));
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

    /// Follows the mouse, the wheel and the keys.
    pub fn event(&mut self, event: &Event, items: &dyn Items) -> Option<CommandAction> {
        if let Some(input) = &mut self.input {
            match input.event(event) {
                Some(FieldAction::Focus) => return Some(CommandAction::InputFocus),
                Some(FieldAction::Button) => return Some(CommandAction::InputButton),
                None => {}
            }
        }
        let action = match *event {
            Event::Key(Key::Escape) => return Some(CommandAction::Dismissed),
            Event::Key(Key::Tab) => self.list.event(&Event::Key(Key::Enter), items),
            // The first click has picked already.
            Event::DoubleClick(x, y) if self.list.row_at(x, y).is_some() => return None,
            _ => self.list.event(event, items),
        };
        match action? {
            ListAction::Activated(i) => Some(CommandAction::Picked(i)),
            // A key only moves the selection; a click picks.
            ListAction::Selected(i) => (!matches!(event, Event::Key(_))).then_some(CommandAction::Picked(i)),
            ListAction::EmptyAction => None,
        }
    }

    /// Draws the panel, the input box and the rows on screen.
    pub fn paint(&self, p: &mut Painter, items: &dyn Items) {
        let t = p.theme;
        p.fill(self.rect, RADIUS, t.surface);
        p.clip(self.rect, |p| {
            if let Some(input) = &self.input {
                input.paint(p);
                p.hairline(self.rect.x, self.rect.y + INPUT - 1.0, self.rect.w);
            }
            self.list.paint(p, items);
        });
        p.frame(self.rect, RADIUS, 1.0, t.border);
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
        assert_eq!(key(&mut l, Key::Enter), Some(CommandAction::Picked(1)));
        assert_eq!(key(&mut l, Key::Tab), Some(CommandAction::Picked(1)));
        assert_eq!(key(&mut l, Key::Escape), Some(CommandAction::Dismissed));
        let (x, y) = (20.0, PAD + 2.5 * HEIGHT);
        assert_eq!(l.event(&Event::Down(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), Some(CommandAction::Picked(2)));
        assert_eq!(l.event(&Event::DoubleClick(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), None);
        assert_eq!(l.selected(), Some(2));
    }

    #[test]
    fn input_presses_buttons_and_rows_have_distinct_actions() {
        let items = ids(3);
        let mut l = CommandList::with_input("", "搜尋");
        l.input.as_mut().unwrap().button = Some(crate::widgets::Button::icon_only(Icon::Close, "清除"));
        l.set_rect(Rect::new(10.0, 20.0, 400.0, l.height(3, 8)));
        l.update(&items);
        let edit = l.edit_rect().unwrap();
        let (x, y) = (edit.x + 1.0, edit.y + 1.0);
        for press in [Event::Down(x, y), Event::DoubleClick(x, y)] {
            assert_eq!(l.event(&press, &items), Some(CommandAction::InputFocus));
            assert_eq!(l.event(&Event::Up(x, y), &items), None);
        }
        let b = l.input.as_ref().unwrap().button.as_ref().unwrap().rect;
        assert_eq!(l.event(&Event::Down(b.x + 1.0, b.y + 1.0), &items), None);
        assert_eq!(l.event(&Event::Up(b.x + 1.0, b.y + 1.0), &items), Some(CommandAction::InputButton));
        assert_eq!(l.selected(), Some(0));
        l.input.as_mut().unwrap().disabled = true;
        assert_eq!(l.event(&Event::Down(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), None);
        let y = l.list.rect().y + 1.5 * HEIGHT;
        assert_eq!(l.event(&Event::Down(x, y), &items), None);
        assert_eq!(l.event(&Event::Up(x, y), &items), Some(CommandAction::Picked(1)));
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
