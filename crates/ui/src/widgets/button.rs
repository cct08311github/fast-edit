use super::{outline_if_alike, Focus, Press, Visual};
use crate::icons::{self, Icon};
use crate::input::{Event, Key};
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{CONTROL, CORNER, GAP};

/// What a button is for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum ButtonKind {
    /// The one main action of a view.
    Primary,
    /// Any other action.
    Normal,
    /// An action that destroys something. It always carries an icon: the one given,
    /// such as [`Icon::Trash`], or else a warning.
    Danger,
    /// Only an icon, without a box until the pointer is on it.
    Icon,
}

/// A push button.
#[derive(Clone)]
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
    press: Press<()>,
}

/// The words stay out: they may be someone's.
impl std::fmt::Debug for Button {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let mut s = f.debug_struct("Button");
        s.field("kind", &self.kind).field("rect", &self.rect).field("disabled", &self.disabled);
        s.field("focus", &self.focus).finish_non_exhaustive()
    }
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

    /// Shows an icon before the words.
    pub fn with_icon(mut self, icon: Icon) -> Button {
        self.icon = Some(icon);
        self
    }

    /// The icon drawn: a destroying action is not told by colour alone.
    fn mark(&self) -> Option<Icon> {
        self.icon.or((self.kind == ButtonKind::Danger).then_some(Icon::Warning))
    }

    /// The width its content asks for, on the spacing grid.
    pub fn width(&self, m: &dyn Measure) -> f32 {
        if self.kind == ButtonKind::Icon {
            return CONTROL;
        }
        let icon = self.mark().map_or(0.0, |_| icons::SIZE + GAP);
        let w = m.measure(&self.label, Font::Body, None).0 + icon + 6.0 * GAP;
        ((w / GAP).ceil() * GAP).max(18.0 * GAP)
    }

    /// Returns true when the button is activated: clicked, or Enter or Space while it
    /// has the focus.
    pub fn event(&mut self, event: &Event) -> bool {
        if !event.is_finite() {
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
        // Nothing gets held while disabled, to fire once enabled again.
        if self.disabled {
            self.press.held = None;
        }
        let keyed = matches!(event, Event::Key(Key::Enter | Key::Space)) && self.focus != Focus::None;
        if keyed && self.focus == Focus::Pointer {
            self.focus = Focus::Keyboard;
        }
        !self.disabled && (clicked || keyed)
    }

    /// Forgets the pointer.
    pub(crate) fn release(&mut self) {
        self.press = Press::default();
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
        // An icon button has no box at rest, except where fills cannot tell that it is
        // disabled: there the box it loses does.
        let flat = t.disabled == t.control;
        let ghost = self.kind == ButtonKind::Icon && visual == Visual::Normal;
        if !ghost {
            p.fill(r, CORNER, fill);
        }
        let hot = matches!(visual, Visual::Hover | Visual::Pressed);
        // What is disabled loses its border, so that colour is not all that says it.
        match self.kind {
            ButtonKind::Normal if !self.disabled => p.frame(r, CORNER, 1.0, if hot { t.accent } else { t.border }),
            ButtonKind::Icon if ghost && flat => p.frame(r, CORNER, 1.0, t.border),
            _ => {}
        }
        outline_if_alike(p, r, visual, fill, rest, ink);
        match self.mark() {
            Some(icon) if self.kind == ButtonKind::Icon => p.icon(r, icon, ink),
            Some(icon) => {
                let words = p.measure(&self.label, Font::Body, None).0;
                let all = (icons::SIZE + GAP + words).min((r.w - 2.0 * GAP).max(0.0));
                let x = r.x + (r.w - all) / 2.0;
                p.clip(r, |p| {
                    p.icon(Rect::new(x, r.y, icons::SIZE, r.h), icon, ink);
                    let at = x + icons::SIZE + GAP;
                    p.text(Text::new(Rect::new(at, r.y, x + all - at, r.h), &self.label, Font::Body, ink));
                });
            }
            None => {
                let inner = Rect::new(r.x + GAP, r.y, r.w - 2.0 * GAP, r.h);
                p.text(Text::new(inner, &self.label, Font::Body, ink).centered());
            }
        }
        if self.focus == Focus::Keyboard && !self.disabled {
            p.focus_ring(r, CORNER);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fake::Fake;
    use crate::paint::Shape;
    use crate::theme::LIGHT;

    fn button() -> Button {
        let mut b = Button::new("儲存", ButtonKind::Primary);
        b.rect = Rect::new(0.0, 0.0, 80.0, CONTROL);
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

    #[test]
    fn a_danger_button_has_an_icon() {
        let drawn = |b: Button| {
            let mut p = Painter::new(LIGHT, 1.0, &Fake);
            b.paint(&mut p);
            let icon = |s: &Shape| match s {
                Shape::Icon { icon, .. } => Some(*icon),
                _ => None,
            };
            p.finish().iter().find_map(icon)
        };
        let mut b = button();
        b.kind = ButtonKind::Danger;
        assert_eq!(drawn(b.clone()), Some(Icon::Warning));
        assert_eq!(drawn(b.clone().with_icon(Icon::Trash)), Some(Icon::Trash));
        assert!(b.width(&Fake) >= Button::new("儲存", ButtonKind::Normal).width(&Fake));
        b.kind = ButtonKind::Primary;
        assert_eq!(drawn(b), None);
    }

    #[test]
    fn disabled_differs_in_shape_not_only_colour() {
        let framed = |b: &Button| {
            let mut p = Painter::new(LIGHT, 1.0, &Fake);
            b.paint(&mut p);
            p.finish().iter().any(|s| matches!(s, Shape::Frame { .. }))
        };
        let mut b = button();
        b.kind = ButtonKind::Normal;
        assert!(framed(&b));
        b.disabled = true;
        assert!(!framed(&b));
    }

    #[test]
    fn a_press_while_disabled_never_fires() {
        let mut b = button();
        b.disabled = true;
        b.event(&Event::Down(4.0, 4.0));
        b.disabled = false;
        assert!(!b.event(&Event::Up(4.0, 4.0)));
    }
}
