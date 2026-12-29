use super::Button;
use crate::icons::{self, Icon};
use crate::input::Event;
use crate::paint::{Font, Measure, Painter, Rect, Text};
use crate::theme::{HEIGHT, RADIUS, SPACE};

const PAD: f32 = 4.0 * SPACE;

/// What a message card reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CardKind {
    /// Something worth knowing.
    Info,
    /// Something to watch out for.
    Warning,
    /// Something that failed.
    Error,
}

/// A message: what happened, why, what to do next, and buttons to do it.
#[derive(Clone, Debug)]
pub struct Card {
    /// How serious it is.
    pub kind: CardKind,
    /// What happened.
    pub title: String,
    /// Why.
    pub reason: String,
    /// What the person can do now.
    pub next: String,
    /// The actions, the main one first. The caller moves focus among them.
    pub buttons: Vec<Button>,
    rect: Rect,
    title_rect: Rect,
    reason_rect: Rect,
    next_rect: Rect,
}

impl Card {
    /// A card not yet placed.
    pub fn new(kind: CardKind, title: &str, reason: &str, next: &str, buttons: Vec<Button>) -> Card {
        let (title, reason, next, none) = (title.into(), reason.into(), next.into(), Rect::default());
        Card { kind, title, reason, next, buttons, rect: none, title_rect: none, reason_rect: none, next_rect: none }
    }

    /// Lays the card out from its top left corner and returns its height.
    pub fn place(&mut self, x: f32, y: f32, width: f32, m: &dyn Measure) -> f32 {
        let left = x + PAD + icons::SIZE + 2.0 * SPACE;
        let room = (x + width - PAD - left).max(1.0);
        let mut at = y + PAD;
        let mut block = |text: &str, font: Font| {
            if text.is_empty() {
                return Rect::default();
            }
            let h = m.measure(text, font, Some(room)).1.max(font.line());
            let r = Rect::new(left, at, room, h);
            at = r.bottom() + SPACE;
            r
        };
        self.title_rect = block(&self.title, Font::Title);
        self.reason_rect = block(&self.reason, Font::Body);
        self.next_rect = block(&self.next, Font::Body);
        if !self.buttons.is_empty() {
            at += 2.0 * SPACE;
            // Buttons that do not fit in a row go on the next one.
            let mut bx = left;
            for b in &mut self.buttons {
                let w = b.width(m).min(room);
                if bx > left && bx + w > left + room {
                    bx = left;
                    at += HEIGHT + 2.0 * SPACE;
                }
                b.rect = Rect::new(bx, at, w, HEIGHT);
                bx += w + 2.0 * SPACE;
            }
            at += HEIGHT + SPACE;
        }
        let height = (at - SPACE + PAD - y).max(2.0 * PAD + Font::Title.line());
        self.rect = Rect::new(x, y, width, height);
        self.rect.h
    }

    /// Where the card is.
    pub fn rect(&self) -> Rect {
        self.rect
    }

    /// Gives a mouse event to every button and returns the index of a clicked one.
    /// Keys go to the focused button instead.
    pub fn event(&mut self, event: &Event) -> Option<usize> {
        if matches!(event, Event::Key(_)) {
            return None;
        }
        let mut hit = None;
        for (i, b) in self.buttons.iter_mut().enumerate() {
            if b.event(event) {
                hit = Some(i);
            }
        }
        hit
    }

    /// Draws it. The shape of the icon tells the kind, not only its colour.
    pub fn paint(&self, p: &mut Painter) {
        let t = p.theme;
        p.fill(self.rect, RADIUS, t.surface);
        p.frame(self.rect, RADIUS, 1.0, t.border);
        let (icon, color) = match self.kind {
            CardKind::Info => (Icon::Info, t.accent),
            CardKind::Warning => (Icon::Warning, t.warning),
            CardKind::Error => (Icon::Error, t.error),
        };
        let line = Font::Title.line();
        p.icon(Rect::new(self.rect.x + PAD, self.rect.y + PAD, icons::SIZE, line), icon, color);
        p.text(Text::new(self.title_rect, &self.title, Font::Title, t.text).wrapped());
        p.text(Text::new(self.reason_rect, &self.reason, Font::Body, t.text_dim).wrapped());
        p.text(Text::new(self.next_rect, &self.next, Font::Body, t.text).wrapped());
        for b in &self.buttons {
            b.paint(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::widgets::ButtonKind;

    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, s: &str, f: Font, wrap: Option<f32>) -> (f32, f32) {
            let w = s.chars().count() as f32 * f.size();
            let lines = wrap.map_or(1.0, |room| (w / room).ceil().max(1.0));
            (wrap.map_or(w, |room| w.min(room)), lines * f.line())
        }
    }

    #[test]
    fn even_an_empty_card_has_room_for_its_icon() {
        let mut c = Card::new(CardKind::Info, "", "", "", vec![]);
        assert!(c.place(8.0, 36.0, 120.0, &Fixed) >= 2.0 * PAD + Font::Title.line());
    }

    #[test]
    fn layout_wraps_text_and_buttons_and_clicks_reach_them() {
        let buttons = vec![Button::new("重試", ButtonKind::Primary), Button::new("取消", ButtonKind::Normal)];
        let mut c = Card::new(CardKind::Error, "無法儲存", &"原因".repeat(50), "", buttons);
        let wide = c.place(0.0, 0.0, 600.0, &Fixed);
        assert_eq!(c.buttons[0].rect.y, c.buttons[1].rect.y);
        let narrow = c.place(0.0, 0.0, 150.0, &Fixed);
        assert!(narrow > wide && c.buttons[1].rect.y > c.buttons[0].rect.bottom());
        assert!(c.buttons.iter().all(|b| b.rect.bottom() <= c.rect().bottom() && b.rect.right() <= 150.0));
        let r = c.buttons[1].rect;
        assert_eq!(c.event(&Event::Down(r.x + 1.0, r.y + 1.0)), None);
        assert_eq!(c.event(&Event::Up(r.x + 1.0, r.y + 1.0)), Some(1));
        assert_eq!(c.event(&Event::Key(crate::input::Key::Enter)), None);
        for width in [0.0, 1.0, 40.0] {
            assert!(c.place(0.0, 0.0, width, &Fixed).is_finite());
        }
    }
}
