use super::{Button, Focus};
use crate::icons::{self, Icon};
use crate::input::Event;
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{COMPACT, CONTROL, CORNER, FOCUS, GAP};

/// Stands for any content of a masked field.
const DOTS: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// What happened to a field.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum FieldAction {
    /// The box was pressed: show the edit control and give it the focus.
    Focus,
    /// The button in the box was clicked.
    Button,
}

/// The frame of a one line text field: label, box, hint and error message. Typing is
/// left to a system edit control placed on [`Field::edit_rect`], so input methods work
/// as usual. Show it only while [`Field::editing`]; otherwise the field draws what it
/// was given to show, so a secret need never be handed over.
#[derive(Clone, Default)]
pub struct Field {
    /// Above the box; empty for none.
    pub label: String,
    /// In the box while it is empty and not focused.
    pub placeholder: String,
    /// Whether the edit control holds anything, kept up to date by the caller.
    pub filled: bool,
    /// What to draw while the edit control is out of sight, if the caller cares to
    /// give it; never remembered by the renderer.
    pub shown: Option<String>,
    /// Draw dots, the same number whatever there is.
    pub masked: bool,
    /// Draw `shown` with every character as wide as the next.
    pub mono: bool,
    /// Why the value will not do and what to do about it.
    pub error: Option<String>,
    /// At the left inside the box.
    pub icon: Option<Icon>,
    /// At the right inside the box, such as one that clears; made with
    /// [`Button::icon_only`].
    pub button: Option<Button>,
    /// Whether it can be used.
    pub disabled: bool,
    /// Whether the edit control has the focus.
    pub focused: bool,
    hover: bool,
    label_rect: Rect,
    frame: Rect,
    message: Rect,
}

/// The words stay out: they may be secret.
impl std::fmt::Debug for Field {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let mut s = f.debug_struct("Field");
        s.field("filled", &self.filled).field("masked", &self.masked).field("focused", &self.focused);
        s.field("disabled", &self.disabled).finish_non_exhaustive()
    }
}

impl Field {
    /// An empty field with a hint.
    pub fn new(placeholder: &str) -> Field {
        Field { placeholder: placeholder.into(), ..Field::default() }
    }

    /// Places label, box and message from the top left corner down, and returns the
    /// height taken. Call again when the label, the error or the button changes.
    pub fn place(&mut self, x: f32, y: f32, width: f32, m: &dyn Measure) -> f32 {
        let label = if self.label.is_empty() { 0.0 } else { Font::Body.line() + GAP };
        self.label_rect = Rect::new(x, y, width, label - GAP);
        self.place_box(Rect::new(x, y + label, width, CONTROL));
        let mut bottom = self.frame.bottom();
        self.message = Rect::default();
        if let Some(e) = &self.error {
            let room = (width - icons::SIZE - GAP).max(1.0);
            let h = m.measure(e, Font::Small, Some(room)).1.max(Font::Small.line());
            self.message = Rect::new(x, bottom + GAP, width, h);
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
        let left = 2.0 * GAP + self.icon.map_or(0.0, |_| icons::SIZE + GAP);
        let right = self.button.as_ref().map_or(2.0 * GAP, |b| f.right() - b.rect.x + GAP);
        let h = Font::Body.line();
        Rect::new(f.x + left, f.y + (f.h - h) / 2.0, f.w - left - right, h)
    }

    /// Whether the field can draw its content itself.
    fn draws_content(&self) -> bool {
        self.masked || self.shown.is_some()
    }

    /// Whether the edit control should be visible.
    pub fn editing(&self) -> bool {
        !self.disabled && (self.focused || (self.filled && !self.draws_content()))
    }

    /// Follows the mouse, and gives keys to the button while that has the focus.
    pub fn event(&mut self, event: &Event) -> Option<FieldAction> {
        match *event {
            Event::Move(x, y) => self.hover = self.frame.contains(x, y),
            Event::Leave => self.hover = false,
            _ => {}
        }
        if self.disabled || !event.is_finite() {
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
        p.fill(f, CORNER, if self.disabled { t.disabled } else { t.control });
        // Width as well as colour tells an error or the focus apart.
        let error = self.error.is_some() && !self.disabled;
        let (width, edge) = match () {
            _ if error => (FOCUS, t.error),
            _ if self.focused => (FOCUS, t.accent),
            _ if self.hover => (1.0, t.accent),
            _ => (1.0, t.border),
        };
        // Without its border a field reads as not there to be typed in.
        if !self.disabled {
            p.frame(f, CORNER, width, edge);
        }
        // The error border hides the focus one, so a ring says it.
        if error && self.focused {
            p.focus_ring(f, CORNER);
        }
        if let Some(icon) = self.icon {
            p.icon(Rect::new(f.x + 2.0 * GAP, f.y, icons::SIZE, f.h), icon, dim);
        }
        if let Some(b) = &self.button {
            let mut b = b.clone();
            b.disabled |= self.disabled;
            // A ring outside would cross the box's border; this one is inside.
            if b.focus == Focus::Keyboard && !b.disabled {
                b.focus = Focus::None;
                b.paint(p);
                p.frame(b.rect, CORNER, FOCUS, t.accent);
            } else {
                b.paint(p);
            }
        }
        let at = self.edit_rect();
        match &self.shown {
            _ if self.focused => {}
            _ if !self.filled => p.text(Text::new(at, &self.placeholder, Font::Body, dim)),
            _ if self.masked => p.text(Text::new(at, DOTS, Font::Body, ink)),
            Some(words) => {
                let font = if self.mono { Font::Mono } else { Font::Body };
                p.text(Text::new(at, words, font, ink).sensitive());
            }
            None => {}
        }
        if let (Some(e), true) = (&self.error, self.message.h > 0.0) {
            let m = self.message;
            p.icon(Rect::new(m.x, m.y, icons::SIZE, Font::Small.line()), Icon::Warning, t.error);
            let x = m.x + icons::SIZE + GAP;
            p.text(Text::wrapped(Rect::new(x, m.y, m.right() - x, m.h), e, Font::Small, t.error));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;
    use crate::paint::Shape;
    use crate::theme::LIGHT;

    #[test]
    fn height_counts_label_and_error_and_the_edit_stays_inside() {
        let mut f = Field::new("例如：工作日誌");
        assert_eq!(f.place(0.0, 0.0, 200.0, &Fake), CONTROL);
        f.label = "名稱".into();
        f.error = Some("名稱不能空白".into());
        f.button = Some(Button::icon_only(Icon::Close, "清除"));
        f.icon = Some(Icon::File);
        assert_eq!(f.place(0.0, 0.0, 200.0, &Fake), 24.0 + CONTROL + 4.0 + 18.0);
        let (edit, frame) = (f.edit_rect(), f.box_rect());
        assert!(edit.x > frame.x + icons::SIZE && edit.right() < f.button.as_ref().unwrap().rect.x);
        assert!(edit.y > frame.y && edit.bottom() < frame.bottom());
        for w in [0.0, 1.0, 30.0] {
            f.place(0.0, 0.0, w, &Fake);
            assert!(f.edit_rect().w >= 0.0);
        }
    }

    #[test]
    fn a_press_focuses_and_the_button_clicks() {
        let mut f = Field { button: Some(Button::icon_only(Icon::Close, "清除")), ..Field::new("") };
        f.place(0.0, 0.0, 200.0, &Fake);
        assert_eq!(f.event(&Event::Down(10.0, 10.0)), Some(FieldAction::Focus));
        assert_eq!(f.event(&Event::Up(10.0, 10.0)), None);
        let b = f.button.as_ref().unwrap().rect;
        assert_eq!(f.event(&Event::Down(b.x + 1.0, b.y + 1.0)), None);
        assert_eq!(f.event(&Event::Up(b.x + 1.0, b.y + 1.0)), Some(FieldAction::Button));
        f.disabled = true;
        assert_eq!(f.event(&Event::Down(10.0, 10.0)), None);
        assert!(!f.editing());
    }

    fn words(f: &Field) -> Vec<String> {
        let mut p = Painter::new(LIGHT, 1.0, &Fake);
        f.paint(&mut p);
        let text = |s| match s {
            Shape::Text(t) => Some(t.text().to_string()),
            _ => None,
        };
        p.finish().into_iter().filter_map(text).collect()
    }

    #[test]
    fn content_is_drawn_only_as_allowed() {
        let mut f = Field::new("密碼");
        f.place(0.0, 0.0, 200.0, &Fake);
        assert_eq!((words(&f), f.editing()), (vec!["密碼".into()], false));
        // Filled, and nothing to draw it with: the edit control stays.
        f.filled = true;
        assert!(words(&f).is_empty() && f.editing());
        f.masked = true;
        f.shown = Some("hunter2".into());
        assert!(!f.editing());
        assert_eq!(words(&f), [DOTS]);
        assert!(!format!("{f:?}").contains("hunter2"));
        f.masked = false;
        assert_eq!(words(&f), ["hunter2"]);
    }

    #[test]
    fn what_is_shown_is_not_remembered() {
        let mut f = Field::new("密碼");
        f.place(0.0, 0.0, 200.0, &Fake);
        (f.filled, f.shown) = (true, Some("hunter2".into()));
        let mut p = Painter::new(LIGHT, 1.0, &Fake);
        f.paint(&mut p);
        let shapes = p.finish();
        assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.text() == "hunter2" && t.is_sensitive())));
    }
}
