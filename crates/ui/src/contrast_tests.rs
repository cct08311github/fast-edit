//! Reads the shapes of the gallery sheet, which has every widget in every state, and
//! holds what each one puts on screen to the contrast it needs.
use crate::fake::Fake;
use crate::input::{Event, Key};
use crate::paint::{Align, Painter, Rect, Shape};
use crate::theme::{contrast, SystemColors, Theme, DARK, LIGHT};

#[allow(dead_code)]
#[path = "../examples/gallery/scene.rs"]
mod scene;

/// The colour of the last fill before `end` that covers a point.
fn behind(shapes: &[Shape], end: usize, x: f32, y: f32) -> u32 {
    let at = shapes[..end].iter().rev().find_map(|s| match s {
        Shape::Fill { rect, color, .. } if rect.contains(x, y) => Some(*color),
        _ => None,
    });
    at.expect("the sheet has a background")
}

fn check(theme: Theme, scale: f32) -> usize {
    let mut p = Painter::new(theme, scale, &Fake);
    scene::sheet(&mut p);
    let marks = p.marks.clone();
    let shapes = p.finish();
    for (i, shape) in shapes.iter().enumerate() {
        let (ink, x, y, needed) = match shape {
            Shape::Text(t) => {
                let r = t.rect();
                assert!(r.h >= t.font().line() - 1.0, "cut off: {t:?}");
                let x = match t.align() {
                    Align::Start => r.x + 1.0,
                    Align::Center => r.x + r.w / 2.0,
                    Align::End => r.right() - 1.0,
                };
                // What cannot be used is written fainter on purpose.
                let needed = if t.color() == theme.text_disabled { 3.0 } else { 4.5 };
                (t.color(), x, r.y + r.h / 2.0, needed)
            }
            Shape::Icon { x, y, color, .. } => (*color, x + 8.0, y + 8.0, 3.0),
            Shape::Fill { rect, color, .. } if marks.contains(&i) => {
                (*color, rect.x + rect.w / 2.0, rect.y + rect.h / 2.0, 3.0)
            }
            Shape::Frame { rect, color, .. } => (*color, rect.x - 0.5, rect.y + rect.h / 2.0, 3.0),
            _ => continue,
        };
        let back = behind(&shapes, i, x, y);
        // What fast-look promises of two colours only on certain grounds.
        let plain = [theme.bg, theme.surface, theme.disabled];
        if theme == LIGHT || theme == DARK {
            let grounded = match ink {
                c if c == theme.border => plain.contains(&back),
                c if c == theme.text_dim => [plain.as_slice(), &[theme.hover, theme.selected]].concat().contains(&back),
                _ => true,
            };
            assert!(grounded, "{ink:06X} has no promise on {back:06X}: {shape:?}");
        }
        let got = contrast(ink, back);
        assert!(got >= needed, "{got:.2} for {ink:06X} on {back:06X} at {scale}: {shape:?}");
    }
    shapes.len()
}

#[test]
fn light_and_dark() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        assert!(check(LIGHT, scale) > 150);
        assert!(check(DARK, scale) > 150);
    }
}

#[test]
fn high_contrast_schemes() {
    let white =
        SystemColors { window: 0xFFFFFF, text: 0, highlight: 0x37006E, highlight_text: 0xFFFFFF, gray_text: 0x600000 };
    for colors in [scene::CONTRAST, white] {
        check(Theme::high_contrast(colors), 1.0);
    }
}

#[test]
fn the_themes_draw_the_same_shapes() {
    assert_eq!(check(LIGHT, 1.0), check(DARK, 1.0));
}

#[test]
fn tiny_and_overlong_do_not_panic() {
    use crate::widgets::*;
    let now = std::time::Instant::now();
    let long = "很長的文字 without end ".repeat(10_000);
    for size in [0.0, 1.0, 7.0, 25.0] {
        let bounds = Rect::new(0.0, 0.0, size, size);
        let mut p = Painter::new(LIGHT, 1.25, &Fake);

        let mut button = Button::new(&long, ButtonKind::Primary);
        button.rect = bounds;
        button.paint(&mut p);

        let mut bar = Scrollbar::new(Axis::Horizontal);
        bar.rect = bounds;
        bar.set_range(1e9, size.into());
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
        assert!(!p.finish().is_empty());
    }
}

/// What one widget in one state puts on screen.
fn shapes(theme: Theme, paint: impl FnOnce(&mut Painter)) -> Vec<Shape> {
    let mut p = Painter::new(theme, 1.0, &Fake);
    paint(&mut p);
    p.finish()
}

fn all_differ(what: &str, states: &[(&str, Vec<Shape>)]) {
    for (i, (name, drawn)) in states.iter().enumerate() {
        for (other, same) in &states[i + 1..] {
            assert!(drawn != same, "{what}: {name} looks like {other}");
        }
    }
}

#[test]
fn every_state_can_be_told_apart_in_high_contrast() {
    use crate::icons::Icon;
    use crate::widgets::*;
    let theme = Theme::high_contrast(scene::CONTRAST);
    let mid = (40.0, 14.0);
    let (over, down) = (Event::Move(mid.0, mid.1), Event::Down(mid.0, mid.1));

    let kinds = [ButtonKind::Primary, ButtonKind::Normal, ButtonKind::Danger, ButtonKind::Icon];
    for kind in kinds {
        let button = |change: &dyn Fn(&mut Button)| {
            let mut b = Button::new("儲存", kind).with_icon(Icon::Plus);
            b.rect = Rect::new(0.0, 0.0, 80.0, 28.0);
            change(&mut b);
            shapes(theme, |p| b.paint(p))
        };
        let states = [
            ("rest", button(&|_| {})),
            (
                "hover",
                button(&|b| {
                    b.event(&over);
                }),
            ),
            (
                "pressed",
                button(&|b| {
                    b.event(&down);
                }),
            ),
            ("focus", button(&|b| b.focus = Focus::Keyboard)),
            ("disabled", button(&|b| b.disabled = true)),
        ];
        all_differ(&format!("{kind:?}"), &states);
    }

    let row = |change: &dyn Fn(&mut List, &mut scene::Sample)| {
        let mut items = scene::people();
        let mut list = List::new("");
        list.set_rect(Rect::new(0.0, 0.0, 200.0, 84.0));
        list.update(&items);
        // The first row is looked at, so the selection is elsewhere.
        list.select(2, &items);
        change(&mut list, &mut items);
        shapes(theme, |p| list.paint(p, &items))
    };
    let states = [
        ("rest", row(&|_, _| {})),
        (
            "hover",
            row(&|l, i| {
                l.event(&over, i);
            }),
        ),
        (
            "pressed",
            row(&|l, i| {
                l.event(&down, i);
            }),
        ),
        ("selected", row(&|l, i| l.select(0, i))),
        (
            "focused",
            row(&|l, i| {
                l.select(0, i);
                l.focus = Focus::Keyboard;
            }),
        ),
        ("disabled", row(&|_, i| i.0[0].2 = false)),
    ];
    all_differ("row", &states);

    let field = |change: &dyn Fn(&mut Field)| {
        let mut f = Field::new("名稱");
        change(&mut f);
        f.place(0.0, 0.0, 200.0, &Fake);
        f.event(&Event::Leave);
        shapes(theme, |p| f.paint(p))
    };
    let hovered = {
        let mut f = Field::new("名稱");
        f.place(0.0, 0.0, 200.0, &Fake);
        f.event(&over);
        shapes(theme, |p| f.paint(p))
    };
    let states = [
        ("rest", field(&|_| {})),
        ("hover", hovered),
        ("focus", field(&|f| f.focused = true)),
        ("disabled", field(&|f| f.disabled = true)),
        ("error", field(&|f| f.error = Some("不能空白".into()))),
    ];
    all_differ("field", &states);

    let bar = |events: &[Event]| {
        let mut b = Scrollbar::new(Axis::Vertical);
        b.rect = Rect::new(0.0, 0.0, 12.0, 100.0);
        b.set_range(400.0, 100.0);
        for e in events {
            b.event(e);
        }
        shapes(theme, |p| b.paint(p))
    };
    let at = [Event::Move(6.0, 10.0), Event::Down(6.0, 10.0)];
    all_differ("scrollbar", &[("rest", bar(&[])), ("hover", bar(&at[..1])), ("dragged", bar(&at))]);
}

#[test]
fn a_held_row_has_an_edge_that_a_hovered_one_lacks() {
    use crate::widgets::List;
    for theme in [LIGHT, DARK] {
        let edged = |event: Event| {
            let items = scene::people();
            let mut list = List::new("");
            list.set_rect(Rect::new(0.0, 0.0, 200.0, 84.0));
            list.update(&items);
            list.select(2, &items);
            list.event(&event, &items);
            shapes(theme, |p| list.paint(p, &items)).iter().filter(|s| matches!(s, Shape::Frame { .. })).count()
        };
        assert_eq!((edged(Event::Move(40.0, 14.0)), edged(Event::Down(40.0, 14.0))), (0, 1));
    }
}
