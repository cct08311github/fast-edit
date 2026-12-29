use super::{Button, Focus};
use crate::icons::{self, Icon};
use crate::input::Event;
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{COMPACT, HEIGHT, RADIUS, SPACE};

/// What happened to a field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldAction {
    /// The box was pressed: show the edit control and give it the focus.
    Focus,
    /// The button in the box was clicked.
    Button,
}

/// The frame of a one line text field: label, box, hint and error message. Typing is
/// left to a system edit control placed on [`Field::edit_rect`], so input methods work
/// as usual. Show it only while [`Field::editing`]. The field still draws the text
/// when disabled or unfocused, so static views need no edit control. A live EDIT must
/// be opaque and cover the same pixel-snapped rectangle as this fallback text.
#[derive(Clone, Debug, Default)]
pub struct Field {
    /// Above the box; empty for none.
    pub label: String,
    /// In the box while it is empty and not focused.
    pub placeholder: String,
    /// A copy of what the edit control holds, kept up to date by the caller.
    pub value: String,
    /// Why the value will not do and what to do about it.
    pub error: Option<String>,
    /// At the left inside the box.
    pub icon: Option<Icon>,
    /// At the right inside the box, such as one that clears; made with
    /// [`Button::icon_only`].
    pub button: Option<Button>,
    /// When true, this control ignores input.
    pub disabled: bool,
    /// Whether the edit control has the focus.
    pub focused: bool,
    hover: bool,
    label_rect: Rect,
    frame: Rect,
    message: Rect,
}

impl Field {
    /// An empty field with a hint.
    pub fn new(placeholder: &str) -> Field {
        Field { placeholder: placeholder.into(), ..Field::default() }
    }

    /// Places label, box and message from the top left corner down, and returns the
    /// height taken. Call again when the label, the error or the button changes.
    pub fn place(&mut self, x: f32, y: f32, width: f32, m: &dyn Measure) -> f32 {
        let label = if self.label.is_empty() { 0.0 } else { Font::Body.line() + SPACE };
        self.label_rect = Rect::new(x, y, width, label - SPACE);
        self.place_box(Rect::new(x, y + label, width, HEIGHT));
        let mut bottom = self.frame.bottom();
        self.message = Rect::default();
        if let Some(e) = &self.error {
            let room = (width - icons::SIZE - SPACE).max(1.0);
            let h = m.measure(e, Font::Small, Some(room)).1.max(Font::Small.line());
            self.message = Rect::new(x, bottom + SPACE, width, h);
            bottom = self.message.bottom();
        }
        bottom - y
    }

    /// Places the box alone.
    pub(crate) fn place_box(&mut self, frame: Rect) {
        self.frame = frame;
        if let Some(b) = &mut self.button {
            let side = COMPACT.min(frame.h);
            b.rect = Rect::new(frame.right() - side - 2.0, frame.y + (frame.h - side) / 2.0, side, side);
        }
    }

    /// The box.
    pub fn box_rect(&self) -> Rect {
        self.frame
    }

    /// Where the edit control goes: one line inside the box, clear of border, icon
    /// and button.
    pub fn edit_rect(&self) -> Rect {
        let f = self.frame;
        let left = 2.0 * SPACE + self.icon.map_or(0.0, |_| icons::SIZE + SPACE);
        let right = self.button.as_ref().map_or(2.0 * SPACE, |b| f.right() - b.rect.x + SPACE);
        let h = Font::Body.line();
        Rect::new(f.x + left, f.y + (f.h - h) / 2.0, f.w - left - right, h)
    }

    /// Whether the edit control should be visible.
    pub fn editing(&self) -> bool {
        !self.disabled && (self.focused || !self.value.is_empty())
    }

    /// Follows the mouse.
    pub fn event(&mut self, event: &Event) -> Option<FieldAction> {
        if self.disabled {
            self.hover = false;
            if let Some(b) = &mut self.button {
                b.press = Default::default();
            }
            return None;
        }
        match *event {
            Event::Move(x, y) => self.hover = self.frame.contains(x, y),
            Event::Leave => self.hover = false,
            _ => {}
        }
        if matches!(event, Event::Key(_)) {
            return None;
        }
        let mut on_button = false;
        if let Some(b) = &mut self.button {
            if b.event(event) {
                return Some(FieldAction::Button);
            }
            on_button = matches!(*event, Event::Down(x, y) | Event::DoubleClick(x, y) if b.rect.contains(x, y));
        }
        match *event {
            Event::Down(x, y) | Event::DoubleClick(x, y) if !on_button && self.frame.contains(x, y) => {
                Some(FieldAction::Focus)
            }
            _ => None,
        }
    }

    /// Draws it.
    pub fn paint(&self, p: &mut Painter) {
        let t = p.theme;
        let ink = if self.disabled { t.text_disabled } else { t.text };
        let dim = if self.disabled { t.text_disabled } else { t.text_dim };
        p.text(Text::new(self.label_rect, &self.label, Font::Body, ink));
        let f = self.frame;
        p.fill(f, RADIUS, if self.disabled { t.disabled } else { t.control });
        // Width as well as colour tells an error or the focus apart.
        let error = self.error.is_some() && !self.disabled;
        let (width, edge) = match () {
            _ if self.disabled => (1.0, t.border),
            _ if error => (2.0, t.error),
            _ if self.focused => (2.0, t.accent),
            _ if self.hover => (1.0, t.accent),
            _ => (1.0, t.border),
        };
        p.frame(f, RADIUS, width, edge);
        // The error border hides the focus one, so a ring says it.
        if error && self.focused {
            p.focus_ring(f, RADIUS);
        }
        if let Some(icon) = self.icon {
            p.icon(Rect::new(f.x + 2.0 * SPACE, f.y, icons::SIZE, f.h), icon, dim);
        }
        if let Some(b) = &self.button {
            let mut b = b.clone();
            b.disabled |= self.disabled;
            // A ring outside would cross the box's border; this one is inside.
            if b.focus == Focus::Keyboard && !b.disabled {
                b.focus = Focus::None;
                b.paint(p);
                p.frame(b.rect, RADIUS, 2.0, t.accent);
            } else {
                b.paint(p);
            }
        }
        if self.disabled || !self.focused {
            let (words, ink) = if self.value.is_empty() { (&self.placeholder, dim) } else { (&self.value, ink) };
            p.text(Text::new(p.snap(self.edit_rect()), words, Font::Body, ink));
        }
        if let (Some(e), true) = (&self.error, self.message.h > 0.0) {
            let m = self.message;
            p.icon(Rect::new(m.x, m.y, icons::SIZE, Font::Small.line()), Icon::Warning, t.error);
            let x = m.x + icons::SIZE + SPACE;
            p.text(Text::new(Rect::new(x, m.y, m.right() - x, m.h), e, Font::Small, t.error).wrapped());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, _: &str, f: Font, _: Option<f32>) -> (f32, f32) {
            (0.0, f.line())
        }
    }

    #[test]
    fn height_counts_label_and_error_and_the_edit_stays_inside() {
        let mut f = Field::new("例如：工作日誌");
        assert_eq!(f.place(0.0, 0.0, 200.0, &Fixed), HEIGHT);
        f.label = "名稱".into();
        f.error = Some("名稱不能空白".into());
        f.button = Some(Button::icon_only(Icon::Close, "清除"));
        f.icon = Some(Icon::File);
        assert_eq!(f.place(0.0, 0.0, 200.0, &Fixed), 24.0 + HEIGHT + 4.0 + 18.0);
        let (edit, frame) = (f.edit_rect(), f.box_rect());
        assert!(edit.x > frame.x + icons::SIZE && edit.right() < f.button.as_ref().unwrap().rect.x);
        assert!(edit.y > frame.y && edit.bottom() < frame.bottom());
        for w in [0.0, 1.0, 30.0] {
            f.place(0.0, 0.0, w, &Fixed);
            assert!(f.edit_rect().w >= 0.0);
        }
    }

    #[test]
    fn disabling_the_field_cancels_its_button_immediately() {
        let mut f = Field { button: Some(Button::icon_only(Icon::Close, "清除")), ..Field::new("") };
        f.place(0.0, 0.0, 200.0, &Fixed);
        let b = f.button.as_ref().unwrap().rect;
        let (x, y) = (b.x + 1.0, b.y + 1.0);
        for event in [Event::Up(x, y), Event::CaptureLost, Event::Leave, Event::Move(x, y)] {
            assert_eq!(f.event(&Event::Down(x, y)), None);
            f.disabled = true;
            assert_eq!(f.event(&event), None);
            assert_eq!(f.button.as_ref().unwrap().press, Default::default());
            assert!(!f.hover);
            f.disabled = false;
            assert_eq!(f.event(&Event::Up(x, y)), None);
        }
    }

    #[test]
    fn a_disabled_field_still_draws_its_value_or_hint_while_focused() {
        use crate::paint::Shape;
        use crate::theme::LIGHT;
        let mut f = Field { focused: true, disabled: true, ..Field::new("提示") };
        f.place(0.0, 0.0, 200.0, &Fixed);
        for (value, shown) in [("", "提示"), ("內容", "內容")] {
            f.value = value.into();
            assert!(!f.editing());
            let mut p = Painter::new(LIGHT, 1.0, &Fixed);
            f.paint(&mut p);
            assert!(p.finish().iter().any(|s| {
                matches!(s, Shape::Text(t) if t.text == shown && t.color == LIGHT.text_disabled)
            }));
        }
        (f.focused, f.disabled) = (false, false);
        let mut p = Painter::new(LIGHT, 1.0, &Fixed);
        f.paint(&mut p);
        assert!(p.finish().iter().any(|s| matches!(s, Shape::Text(t) if t.text == "內容")));
    }

    #[test]
    fn an_unfocused_value_is_drawn_within_the_opaque_edit_bounds() {
        use crate::paint::Shape;
        use crate::theme::LIGHT;
        let mut field = Field::new("提示");
        field.value = "保留內容".into();
        field.place(12.3, 7.1, 205.7, &Fixed);
        assert!(field.editing());
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let mut p = Painter::new(LIGHT, scale, &Fixed);
            let area = p.snap(field.edit_rect());
            field.paint(&mut p);
            assert!(p.finish().iter().any(|s| matches!(s,
                Shape::Text(t) if t.text == field.value && t.rect == area
            )));
        }
        field.focused = true;
        let mut p = Painter::new(LIGHT, 1.0, &Fixed);
        field.paint(&mut p);
        assert!(!p.finish().iter().any(|s| matches!(s, Shape::Text(t) if t.text == field.value)));
    }

    #[test]
    fn a_press_focuses_and_the_button_clicks() {
        let mut f = Field { button: Some(Button::icon_only(Icon::Close, "清除")), ..Field::new("") };
        f.place(0.0, 0.0, 200.0, &Fixed);
        assert_eq!(f.event(&Event::Down(10.0, 10.0)), Some(FieldAction::Focus));
        assert_eq!(f.event(&Event::Up(10.0, 10.0)), None);
        let b = f.button.as_ref().unwrap().rect;
        assert_eq!(f.event(&Event::Down(b.x + 1.0, b.y + 1.0)), None);
        assert_eq!(f.event(&Event::Up(b.x + 1.0, b.y + 1.0)), Some(FieldAction::Button));
        f.disabled = true;
        assert_eq!(f.event(&Event::Down(10.0, 10.0)), None);
        assert!(!f.editing());
    }
}
