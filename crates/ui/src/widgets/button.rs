use super::{outline_if_alike, Focus, Press, Visual};
use crate::icons::{self, Icon};
use crate::input::{Event, Key};
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{HEIGHT, RADIUS, SPACE};

/// What a button is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ButtonKind {
    /// The one main action of a view.
    Primary,
    /// Any other action.
    Normal,
    /// An action that destroys something.
    Danger,
    /// Only an icon, without a box until the pointer is on it.
    Icon,
}

/// A push button.
#[derive(Clone, Debug)]
pub struct Button {
    /// The words on it; for an icon button, its name for a tooltip.
    pub label: String,
    /// Shown before the words, or alone.
    pub icon: Option<Icon>,
    /// What it is for.
    pub kind: ButtonKind,
    /// Where it is, set by the caller.
    pub rect: Rect,
    /// Whether it can be used.
    pub disabled: bool,
    /// Keyboard focus, set by the caller.
    pub focus: Focus,
    /// Pointer state.
    pub press: Press<()>,
}

impl Button {
    /// A button with words.
    pub fn new(label: &str, kind: ButtonKind) -> Button {
        Button {
            label: label.into(),
            icon: None,
            kind,
            rect: Rect::default(),
            disabled: false,
            focus: Focus::None,
            press: Press::default(),
        }
    }

    /// A button showing only an icon.
    pub fn icon_only(icon: Icon, name: &str) -> Button {
        Button { icon: Some(icon), ..Button::new(name, ButtonKind::Icon) }
    }

    /// The width its content asks for, on the spacing grid.
    pub fn width(&self, m: &dyn Measure) -> f32 {
        if self.kind == ButtonKind::Icon {
            return HEIGHT;
        }
        let icon = self.icon.map_or(0.0, |_| icons::SIZE + SPACE);
        let w = m.measure(&self.label, Font::Body, None).0 + icon + 6.0 * SPACE;
        ((w / SPACE).ceil() * SPACE).max(18.0 * SPACE)
    }

    /// Returns true when the button is activated: clicked, or Enter or Space while it
    /// has the focus.
    pub fn event(&mut self, event: &Event) -> bool {
        if !event.is_finite() {
            return false;
        }
        if self.disabled {
            self.press = Press { held: None, ..self.press };
        }
        let rect = self.rect;
        let hit = |x, y| rect.contains(x, y).then_some(());
        // A click keeps the focus but puts the ring away; a key brings it back.
        let pressed = matches!(*event, Event::Down(x, y) | Event::DoubleClick(x, y) if rect.contains(x, y));
        if pressed && self.focus == Focus::Keyboard {
            self.focus = Focus::Pointer;
        }
        let clicked = self.press.pointer(event, hit).is_some();
        let keyed = matches!(event, Event::Key(Key::Enter | Key::Space)) && self.focus != Focus::None;
        if keyed && self.focus == Focus::Pointer {
            self.focus = Focus::Keyboard;
        }
        !self.disabled && (clicked || keyed)
    }

    /// Draws it.
    pub fn paint(&self, p: &mut Painter) {
        let t = p.theme;
        let visual = self.press.visual((), self.disabled);
        let (rest, hover, pressed, ink) = match self.kind {
            ButtonKind::Primary => (t.accent, t.accent_hover, t.accent_pressed, t.on_accent),
            ButtonKind::Danger => (t.danger, t.danger_hover, t.danger_pressed, t.on_danger),
            ButtonKind::Normal | ButtonKind::Icon => (t.control, t.hover, t.pressed, t.text),
        };
        let (fill, ink) = match visual {
            Visual::Normal => (rest, ink),
            Visual::Hover => (hover, ink),
            Visual::Pressed => (pressed, ink),
            Visual::Disabled => (t.disabled, t.text_disabled),
        };
        let r = self.rect;
        let ghost = self.kind == ButtonKind::Icon && matches!(visual, Visual::Normal | Visual::Disabled);
        if !ghost {
            p.fill(r, RADIUS, fill);
        }
        let hot = matches!(visual, Visual::Hover | Visual::Pressed);
        match self.kind {
            ButtonKind::Normal => p.frame(r, RADIUS, 1.0, if hot { t.accent } else { t.border }),
            ButtonKind::Primary | ButtonKind::Danger if self.disabled => p.frame(r, RADIUS, 1.0, t.border),
            _ => {}
        }
        outline_if_alike(p, r, visual, fill, rest, ink);
        match self.icon {
            Some(icon) if self.kind == ButtonKind::Icon => p.icon(r, icon, ink),
            Some(icon) => {
                let words = p.measure(&self.label, Font::Body, None).0;
                let all = (icons::SIZE + SPACE + words).min((r.w - 2.0 * SPACE).max(0.0));
                let x = r.x + (r.w - all) / 2.0;
                p.clip(r, |p| {
                    p.icon(Rect::new(x, r.y, icons::SIZE, r.h), icon, ink);
                    let at = x + icons::SIZE + SPACE;
                    p.text(Text::new(Rect::new(at, r.y, x + all - at, r.h), &self.label, Font::Body, ink));
                });
            }
            None => {
                let inner = Rect::new(r.x + SPACE, r.y, r.w - 2.0 * SPACE, r.h);
                p.text(Text::new(inner, &self.label, Font::Body, ink).centered());
            }
        }
        if self.focus == Focus::Keyboard && !self.disabled {
            p.focus_ring(r, RADIUS);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button() -> Button {
        let mut b = Button::new("儲存", ButtonKind::Primary);
        b.rect = Rect::new(0.0, 0.0, 80.0, HEIGHT);
        b
    }

    #[test]
    fn keys_work_only_with_the_focus() {
        let mut b = button();
        for key in [Key::Enter, Key::Space] {
            assert!(!b.event(&Event::Key(key)));
        }
        b.focus = Focus::Keyboard;
        assert!(b.event(&Event::Key(Key::Enter)) && b.event(&Event::Key(Key::Space)));
        assert!(!b.event(&Event::Key(Key::Tab)));
        b.disabled = true;
        assert!(!b.event(&Event::Key(Key::Enter)));
    }

    #[test]
    fn a_click_needs_both_ends_inside_and_numbers() {
        let mut b = button();
        assert!(!b.event(&Event::Down(5.0, 5.0)));
        assert!(!b.event(&Event::Up(500.0, 5.0)));
        b.event(&Event::Down(5.0, 5.0));
        assert!(!b.event(&Event::Up(f32::NAN, 5.0)));
        assert!(b.event(&Event::Up(5.0, 5.0)));
        b.event(&Event::Down(5.0, 5.0));
        b.event(&Event::CaptureLost);
        assert!(!b.event(&Event::Up(5.0, 5.0)));
    }
}
