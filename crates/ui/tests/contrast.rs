//! Reads the shapes of the gallery sheet, which has every widget in every state, and
//! holds what each one puts on screen to the contrast it needs.
use fast_ui::input::{Event, Key};
use fast_ui::paint::{Align, Font, Measure, Painter, Rect, Shape};
use fast_ui::theme::{contrast, SystemColors, Theme, DARK, LIGHT};

#[allow(dead_code)]
#[path = "../examples/gallery/scene.rs"]
mod scene;

/// Chinese characters as wide as the size, the rest about half.
struct Fake;
impl Measure for Fake {
    fn measure(&self, s: &str, f: Font, wrap: Option<f32>) -> (f32, f32) {
        let w: f32 = s.chars().map(|c| if c.is_ascii() { f.size() * 0.55 } else { f.size() }).sum();
        let lines = wrap.map_or(1.0, |room| (w / room.max(1.0)).ceil().max(1.0));
        (wrap.map_or(w, |room| w.min(room)), lines * f.line())
    }
}

/// The colour of the last fill before `end` that covers a point.
fn behind(shapes: &[Shape], end: usize, x: f32, y: f32) -> u32 {
    let mut at = None;
    let mut visible = vec![true];
    for s in &shapes[..end] {
        let inside = *visible.last().expect("unmatched unclip");
        match s {
            Shape::Clip(rect) => visible.push(inside && rect.contains(x, y)),
            Shape::Unclip => {
                assert!(visible.len() > 1, "unmatched unclip");
                visible.pop();
            }
            Shape::Fill { rect, color, .. } if inside && rect.contains(x, y) => at = Some(*color),
            _ => {}
        }
    }
    at.expect("the sheet has a background")
}

#[test]
fn only_fills_inside_every_active_clip_can_be_the_background() {
    let rect = Rect::new(0.0, 0.0, 10.0, 10.0);
    let fill = |color| Shape::Fill { rect, radius: 0.0, color, mark: false };
    let scene = [
        fill(1), Shape::Clip(Rect { w: 8.0, ..rect }), fill(2),
        Shape::Clip(Rect { h: 4.0, ..rect }), fill(3), Shape::Unclip, fill(4),
        Shape::Unclip, fill(5),
    ];
    assert_eq!(behind(&scene, 5, 2.0, 2.0), 3);
    assert_eq!(behind(&scene, 5, 2.0, 7.0), 2);
    assert_eq!(behind(&scene, 5, 8.0, 2.0), 1);
    assert_eq!(behind(&scene, 7, 2.0, 7.0), 4);
    assert_eq!(behind(&scene, 7, 8.0, 2.0), 1);
    assert_eq!(behind(&scene, 9, 8.0, 2.0), 5);
}

const SCALES: [f32; 5] = [1.0, 1.25, 1.5, 1.75, 2.0];

fn check(theme: Theme, scale: f32) -> usize {
    let mut p = Painter::new(theme, scale, &Fake);
    scene::sheet(&mut p);
    let shapes = p.finish();
    for (i, shape) in shapes.iter().enumerate() {
        let (ink, x, y, needed) = match shape {
            Shape::Text(t) => {
                assert!(t.rect.h >= t.font.line() - 1.0, "cut off: {t:?}");
                let x = match t.align {
                    Align::Start => t.rect.x + 1.0,
                    Align::Center => t.rect.x + t.rect.w / 2.0,
                    Align::End => t.rect.right() - 1.0,
                };
                (t.color, x, t.rect.y + t.rect.h / 2.0, 4.5)
            }
            Shape::Icon { x, y, color, .. } => (*color, x + 8.0, y + 8.0, 3.0),
            Shape::Fill { rect, color, mark: true, .. } => {
                (*color, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, 3.0)
            }
            Shape::Frame { rect, color, width, .. } => {
                let y = rect.y + rect.h / 2.0;
                let half_pixel = 0.5 / scale;
                // The selected row has a second, separately checked mark on the left.
                let inside = behind(&shapes, i, rect.x + rect.w / 2.0, rect.y + width + half_pixel);
                let got = contrast(*color, inside);
                assert!(got >= 3.0, "{got:.2} for {color:06X} inside {inside:06X} at {scale}: {shape:?}");
                (*color, rect.x - half_pixel, y, 3.0)
            }
            _ => continue,
        };
        let back = behind(&shapes, i, x, y);
        let got = contrast(ink, back);
        assert!(got >= needed, "{got:.2} for {ink:06X} on {back:06X} at {scale}: {shape:?}");
    }
    shapes.len()
}

#[test]
fn light_and_dark() {
    for scale in SCALES {
        assert!(check(LIGHT, scale) > 150);
        assert!(check(DARK, scale) > 150);
    }
}

#[test]
fn high_contrast_schemes() {
    let black =
        SystemColors { window: 0, text: 0xFFFFFF, highlight: 0x1AEBFF, highlight_text: 0, gray_text: 0x3FF23F };
    let white = SystemColors {
        window: 0xFFFFFF,
        text: 0,
        highlight: 0x37006E,
        highlight_text: 0xFFFFFF,
        gray_text: 0x600000,
    };
    for colors in [black, white] {
        for scale in SCALES {
            assert!(check(Theme::high_contrast(colors), scale) > 150);
        }
    }
}

#[test]
fn the_themes_draw_the_same_shapes() {
    assert_eq!(check(LIGHT, 1.0), check(DARK, 1.0));
}

#[test]
fn error_and_keyboard_focus_remain_distinct_on_fields_and_cards() {
    use fast_ui::icons::Icon;
    use fast_ui::widgets::*;
    for theme in [LIGHT, DARK] {
        for scale in SCALES {
            let mut p = Painter::new(theme, scale, &Fake);
            let mut field = Field::new("備註");
            field.error = Some("請修改名稱".into());
            field.focused = true;
            field.place(16.0, 20.0, 300.0, &Fake);
            field.paint(&mut p);
            let mut retry = Button::new("再試一次", ButtonKind::Primary);
            retry.focus = Focus::Keyboard;
            let mut card = Card::new(CardKind::Error, "無法讀取", "格式不符", "請重新選擇", vec![retry]);
            card.place(16.0, 110.0, 300.0, &Fake);
            card.paint(&mut p);
            let error = p.snap(field.box_rect());
            let field_focus = p.snap(field.box_rect().inset(-3.0));
            let button_focus = p.snap(card.buttons[0].rect.inset(-3.0));
            let thick = p.line_width(2.0);
            let shapes = p.finish();
            let frame = |r, ink| shapes.iter().any(|s| matches!(s,
                Shape::Frame { rect, width, color, .. } if *rect == r && *width == thick && *color == ink
            ));
            assert!(frame(error, theme.error));
            assert!(frame(field_focus, theme.accent));
            assert!(frame(button_focus, theme.accent));
            assert!(shapes.iter().any(|s| matches!(s,
                Shape::Icon { icon: Icon::Error, color, .. } if *color == theme.error
            )));
            assert!(shapes.iter().any(|s| matches!(s,
                Shape::Text(t) if t.text == "請修改名稱" && t.color == theme.error
            )));
        }
    }
}

#[test]
fn tiny_and_overlong_do_not_panic() {
    use fast_ui::widgets::*;
    let now = std::time::Instant::now();
    let long = "很長的文字 without end ".repeat(10_000);
    for size in [0.0, 1.0, 7.0, 25.0] {
        let bounds = Rect::new(0.0, 0.0, size, size);
        let mut p = Painter::new(LIGHT, 1.25, &Fake);

        let mut button = Button::new(&long, ButtonKind::Primary);
        button.rect = bounds;
        button.paint(&mut p);

        let mut bar = Scrollbar::new(Axis::Horizontal);
        (bar.rect, bar.content, bar.view) = (bounds, 1e9, size.into());
        bar.event(&Event::Down(0.0, 0.0));
        bar.paint(&mut p);

        let mut items = scene::people();
        items.0[0].1.text = long.clone();
        items.0[0].1.trailing = long.clone();
        let mut list = CommandList::with_input(&long, &long);
        list.set_rect(bounds);
        list.update(&items);
        list.event(&Event::Key(Key::PageDown), &items);
        list.paint(&mut p, &items);

        for mut plain in [List::new(&long), List::two_line(&long).with_action(&long)] {
            plain.set_rect(bounds);
            plain.paint(&mut p, &items);
            plain.update(&items);
            plain.paint(&mut p, &items);
        }

        let mut field = Field::new(&long);
        (field.error, field.button) = (Some(long.clone()), Some(button.clone()));
        field.label = long.clone();
        field.place(0.0, 0.0, size, &Fake);
        field.paint(&mut p);

        let mut card = Card::new(CardKind::Info, &long, "", "", vec![button.clone()]);
        card.place(0.0, 0.0, size, &Fake);
        card.paint(&mut p);

        let mut toast = Toast::default();
        toast.show(&long, Some(&long), now);
        toast.place(bounds, &Fake);
        toast.paint(&mut p);

        let mut tip = Tooltip::default();
        tip.over(Some((bounds, &long)), now);
        tip.paint(&mut p, bounds, now + std::time::Duration::from_secs(1));
        let shapes = p.finish();
        assert!(!shapes.is_empty());
        for shape in shapes {
            let r = match shape {
                Shape::Fill { rect, .. } | Shape::Frame { rect, .. } | Shape::Clip(rect) => rect,
                Shape::Text(t) => t.rect,
                Shape::Icon { x, y, .. } => {
                    assert!(x.is_finite() && y.is_finite());
                    continue;
                }
                Shape::Unclip => continue,
            };
            assert!(r.w >= 0.0 && r.h >= 0.0, "{r:?}");
            assert!([r.x, r.y, r.right(), r.bottom()].into_iter().all(f32::is_finite), "{r:?}");
        }
    }
}
