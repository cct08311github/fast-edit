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
    /// When true, this control ignores input.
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

    /// Returns true when the button is activated: clicked, or Enter or Space.
    pub fn event(&mut self, event: &Event) -> bool {
        if self.disabled {
            self.press = Press::default();
            return false;
        }
        let rect = self.rect;
        let hit = |x, y| rect.contains(x, y).then_some(());
        // A click keeps the focus but puts the ring away; a key brings it back.
        let pressed = matches!(*event, Event::Down(x, y) | Event::DoubleClick(x, y) if rect.contains(x, y));
        if pressed && self.focus == Focus::Keyboard {
            self.focus = Focus::Pointer;
        }
        let clicked = self.press.pointer(event, hit).is_some();
        let keyed = matches!(event, Event::Key(Key::Enter | Key::Space));
        if keyed && self.focus == Focus::Pointer {
            self.focus = Focus::Keyboard;
        }
        clicked || keyed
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
                let room = (r.w - 2.0 * SPACE).max(0.0);
                let words = p.measure(&self.label, Font::Body, None).0.min((room - icons::SIZE - SPACE).max(0.0));
                let all = (icons::SIZE + SPACE + words).min(room);
                let x = r.x + (r.w - all) / 2.0;
                p.clip(r, |p| {
                    p.icon(Rect::new(x, r.y, icons::SIZE, r.h), icon, ink);
                    let at = x + icons::SIZE + SPACE;
                    p.text(Text::new(Rect::new(at, r.y, words, r.h), &self.label, Font::Body, ink));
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
    use crate::paint::Shape;
    use crate::theme::LIGHT;

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, s: &str, font: Font, _: Option<f32>) -> (f32, f32) {
            (s.chars().count() as f32 * 7.0, font.line())
        }
    }

    #[test]
    fn a_disabled_button_cannot_start_or_finish_a_press_or_change_focus() {
        let mut b = Button::new("確定", ButtonKind::Primary);
        b.rect = Rect::new(0.0, 0.0, 100.0, HEIGHT);
        let events = [
            Event::Down(1.0, 1.0), Event::DoubleClick(1.0, 1.0),
            Event::Key(Key::Enter), Event::Key(Key::Space),
        ];
        for event in events {
            b.disabled = false;
            assert!(!b.event(&Event::Down(1.0, 1.0)));
            b.disabled = true;
            let focus = if matches!(event, Event::Key(_)) { Focus::Pointer } else { Focus::Keyboard };
            b.focus = focus;
            assert!(!b.event(&event));
            assert_eq!(b.focus, focus);
            assert_eq!(b.press, Press::default());
            b.disabled = false;
            assert!(!b.event(&Event::Up(1.0, 1.0)));
        }
    }

    #[test]
    fn a_measured_icon_button_keeps_the_label_width_even_at_fractional_positions() {
        struct Fractional;
        impl Measure for Fractional {
            fn measure(&self, _: &str, font: Font, _: Option<f32>) -> (f32, f32) {
                (51.123, font.line())
            }
        }
        let mut b = Button { icon: Some(Icon::Search), ..Button::new("搜尋", ButtonKind::Primary) };
        for scale in [1.0, 1.25, 1.5, 2.0] {
            for x in [24.0, 137.25, 510.5, 999.75] {
                b.rect = Rect::new(x, 0.0, b.width(&Fractional), HEIGHT);
                let mut p = Painter::new(LIGHT, scale, &Fractional);
                b.paint(&mut p);
                let shapes = p.finish();
                let text = shapes
                    .iter()
                    .find_map(|s| match s {
                        Shape::Text(t) => Some(t),
                        _ => None,
                    })
                    .unwrap();
                assert_eq!(text.rect.w, 51.123, "scale={scale}, x={x}");
            }
        }
    }

    #[test]
    fn icons_use_a_square_and_clicking_hides_the_keyboard_ring() {
        let mut b = Button::icon_only(Icon::Close, "關閉");
        assert_eq!(b.width(&Fixed), HEIGHT);
        b.rect = Rect::new(0.0, 0.0, HEIGHT, HEIGHT);
        let mut p = Painter::new(LIGHT, 1.0, &Fixed);
        b.paint(&mut p);
        assert!(matches!(p.finish().as_slice(), [Shape::Icon { icon: Icon::Close, .. }]));
        b.focus = Focus::Keyboard;
        assert!(!b.event(&Event::Down(1.0, 1.0)));
        assert_eq!(b.focus, Focus::Pointer);
        assert!(b.event(&Event::Up(1.0, 1.0)));
        assert!(b.event(&Event::Key(Key::Space)));
        assert_eq!(b.focus, Focus::Keyboard);
        b.kind = ButtonKind::Normal;
        b.label = "123456789".into();
        assert_eq!(b.width(&Fixed), 108.0);
        b.icon = None;
        assert_eq!(b.width(&Fixed), 88.0);
    }
}
