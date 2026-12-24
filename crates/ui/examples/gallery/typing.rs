//! A small text area the program draws itself, to try input methods with: typing goes
//! here while the window itself has the keyboard.
use fast_ui::ime::{Composition, Event, Finish, SegmentKind};
use fast_ui::paint::{Font, Painter, Rect, Text};
use fast_ui::theme::{CORNER, GAP};

/// Characters kept, so that the caret stays inside the box.
const MOST: usize = 24;
const PADDING: f32 = 2.0 * GAP;

#[derive(Default)]
pub struct Typing {
    pub rect: Rect,
    text: String,
    composition: Option<Composition>,
    /// How the last `commit` of a composition went, shown to check it by hand.
    pub finished: Option<Finish>,
    /// The first half of a pair that came as two `WM_CHAR`.
    high: u16,
}

impl Typing {
    fn insert(&mut self, s: &str) {
        self.text.push_str(s);
        let over = self.text.chars().count().saturating_sub(MOST);
        self.text = self.text.chars().skip(over).collect();
    }

    pub fn apply(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Started => {}
                Event::Updated(c) => self.composition = Some(c),
                Event::Committed(s) => {
                    self.composition = None;
                    self.insert(&s);
                }
                Event::Cancelled => self.composition = None,
                _ => {}
            }
        }
    }

    pub fn drop_composition(&mut self) {
        self.composition = None;
    }

    /// One `WM_CHAR`.
    pub fn character(&mut self, unit: u16) {
        let high = std::mem::replace(&mut self.high, 0);
        if unit == 8 {
            self.text.pop();
        } else if (0xD800..0xDC00).contains(&unit) {
            self.high = unit;
        } else if unit >= 32 && unit != 127 {
            let units = [high, unit];
            let units = if high == 0 { &units[1..] } else { &units[..] };
            self.insert(&String::from_utf16_lossy(units));
        }
    }

    /// The width of the text before unit `at` of the composition.
    fn x(&self, p: &Painter, at: usize) -> f32 {
        let mut shown = self.text.clone();
        if let Some(c) = &self.composition {
            shown += &String::from_utf16_lossy(&c.text[..at]);
        }
        self.rect.x + PADDING + p.measure(&shown, Font::Body, None).0
    }

    /// Draws the box and returns where the caret is.
    pub fn paint(&self, p: &mut Painter, caret: bool) -> Rect {
        let (t, r) = (p.theme, self.rect);
        let label = Rect::new(r.x, r.y - Font::Body.line() - GAP, r.w, Font::Body.line());
        let how = self.finished.map_or(String::new(), |how| format!("　上次確定：{how:?}"));
        p.text(Text::new(label, &format!("自繪文字區（試輸入法）{how}"), Font::Body, t.text));
        p.fill(r, CORNER, t.control);
        p.frame(r, CORNER, 1.0, t.border);
        let mut shown = self.text.clone();
        let mut at = 0;
        if let Some(c) = &self.composition {
            shown += &String::from_utf16_lossy(&c.text);
            at = c.cursor;
            for s in &c.segments {
                let (from, to) = (self.x(p, s.range.start), self.x(p, s.range.end));
                let height = if s.kind == SegmentKind::Target { 2.0 } else { 1.0 };
                let color = if s.kind == SegmentKind::Input { t.text_dim } else { t.text };
                p.mark(Rect::new(from + 1.0, r.bottom() - 4.0, to - from - 2.0, height), 0.0, color);
            }
        }
        p.text(Text::new(Rect::new(r.x + PADDING, r.y, r.w - 2.0 * PADDING, r.h), &shown, Font::Body, t.text));
        let here = Rect::new(self.x(p, at), r.y + 4.0, 1.0, r.h - 8.0);
        if caret {
            p.mark(here, 0.0, t.text);
        }
        here
    }
}
