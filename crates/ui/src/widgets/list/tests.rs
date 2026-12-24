use super::*;
use crate::fake::Fake;
use crate::paint::Measure;
use crate::paint::{Painter, Shape};
use crate::theme::LIGHT;

/// Ids in order; odd multiples of 1000 cannot be chosen.
pub(crate) struct Ids(pub Vec<u64>);
impl Items for Ids {
    fn count(&self) -> usize {
        self.0.len()
    }
    fn id(&self, i: usize) -> u64 {
        self.0[i]
    }
    fn row(&self, i: usize) -> Row {
        Row { text: format!("項目 {}", self.0[i]), ..Row::default() }
    }
    fn enabled(&self, i: usize) -> bool {
        self.0[i] % 2000 != 1000
    }
}
pub(crate) fn ids(n: u64) -> Ids {
    Ids((1..=n).collect())
}

/// Ten rows high, at 10, 20.
fn list(items: &Ids) -> List {
    let mut l = List::new("還沒有筆記");
    l.set_rect(Rect::new(10.0, 20.0, 300.0, 10.0 * ROW));
    l.update(items);
    l
}
fn key(l: &mut List, items: &Ids, k: Key) -> Option<ListAction> {
    l.event(&Event::Key(k), items)
}
/// The middle of the n-th row on screen.
fn row(n: usize) -> (f32, f32) {
    (30.0, 20.0 + (n as f32 + 0.5) * ROW)
}
fn down(at: (f32, f32)) -> Event {
    Event::Down(at.0, at.1)
}
fn up(at: (f32, f32)) -> Event {
    Event::Up(at.0, at.1)
}
fn click(l: &mut List, items: &Ids, at: (f32, f32)) -> Option<ListAction> {
    l.event(&down(at), items);
    l.event(&up(at), items)
}

#[test]
fn empty_and_single() {
    let none = ids(0);
    let mut l = list(&none);
    assert_eq!((l.selected(), l.visible()), (None, 0..0));
    for k in [Key::Down, Key::End, Key::Enter, Key::PageDown] {
        assert_eq!(key(&mut l, &none, k), None);
    }
    assert_eq!(click(&mut l, &none, row(0)), None);
    l.select(3, &none);
    let one = ids(1);
    l.update(&one);
    assert_eq!((l.selected(), l.visible()), (Some(0), 0..1));
    assert_eq!(key(&mut l, &one, Key::Down), None);
    assert_eq!(key(&mut l, &one, Key::Enter), Some(ListAction::Activated(0, one.id(0))));
    assert_eq!(key(&mut l, &one, Key::Tab), None);
    assert_eq!(click(&mut l, &one, row(3)), None);
}

#[test]
fn a_click_selects_and_a_double_click_opens() {
    let items = ids(10);
    let mut l = list(&items);
    l.focus = Focus::Keyboard;
    assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Selected(2, items.id(2))));
    assert_eq!(l.focus, Focus::Pointer);
    assert_eq!(l.event(&Event::DoubleClick(row(2).0, row(2).1), &items), Some(ListAction::Activated(2, items.id(2))));
    assert_eq!(l.event(&up(row(2)), &items), None);
    assert_eq!(key(&mut l, &items, Key::Down), Some(ListAction::Selected(3, items.id(3))));
    assert_eq!(l.focus, Focus::Keyboard);
}

#[test]
fn the_button_of_an_empty_list() {
    let none = ids(0);
    let mut l = List::new("還沒有筆記").with_action("新增筆記");
    l.set_rect(Rect::new(0.0, 0.0, 300.0, 200.0));
    l.update(&none);
    let at = (150.0, 8.0 + ROW + 10.0);
    assert_eq!(click(&mut l, &none, at), Some(ListAction::EmptyAction));
    // Keys reach the button only while the list has the focus.
    assert_eq!(key(&mut l, &none, Key::Enter), None);
    l.focus = Focus::Keyboard;
    assert_eq!(key(&mut l, &none, Key::Enter), Some(ListAction::EmptyAction));
    // With items again, the button is not there to press.
    let some = ids(10);
    l.update(&some);
    assert_eq!(click(&mut l, &some, at), Some(ListAction::Selected(1, some.id(1))));
}

#[test]
fn a_million_rows() {
    let items = ids(1_000_000);
    let mut l = list(&items);
    assert_eq!(l.visible(), 0..10);
    key(&mut l, &items, Key::End);
    // The last id is a multiple of 2000 with nothing over, so it can be chosen.
    assert_eq!((l.selected(), l.visible()), (Some(999_999), 999_990..1_000_000));
    key(&mut l, &items, Key::PageUp);
    assert_eq!(l.selected(), Some(999_989));
    key(&mut l, &items, Key::Up);
    assert_eq!((l.selected(), l.visible()), (Some(999_988), 999_988..999_998));
    key(&mut l, &items, Key::Home);
    assert_eq!(key(&mut l, &items, Key::Up), None);
    key(&mut l, &items, Key::PageDown);
    assert_eq!((l.selected(), l.visible()), (Some(10), 1..11));
    assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Selected(3, items.id(3))));
}

#[test]
fn keys_and_clicks_pass_over_disabled_items() {
    let items = Ids(vec![1000, 1, 3000, 2, 5000]);
    let mut l = list(&items);
    assert_eq!(l.selected(), Some(1));
    key(&mut l, &items, Key::Down);
    assert_eq!(l.selected(), Some(3));
    key(&mut l, &items, Key::Down);
    key(&mut l, &items, Key::End);
    assert_eq!(l.selected(), Some(3));
    key(&mut l, &items, Key::Up);
    key(&mut l, &items, Key::Up);
    assert_eq!(l.selected(), Some(1));
    assert_eq!(click(&mut l, &items, row(2)), None);
    l.select(2, &items);
    assert_eq!(l.selected(), Some(1));
    let all_off = Ids(vec![1000, 3000]);
    l.update(&all_off);
    assert_eq!(l.selected(), None);
    assert_eq!(key(&mut l, &all_off, Key::Enter), None);
}

#[test]
fn the_selection_follows_its_item() {
    let mut l = list(&ids(100));
    l.select(20, &ids(100));
    // Item 21 moves to the front, then results grow above it, then it goes.
    let moved = Ids(vec![7, 21, 9]);
    l.update(&moved);
    assert_eq!((l.selected(), l.visible()), (Some(1), 0..3));
    let grown = Ids((100..160).chain([21]).collect());
    l.update(&grown);
    assert_eq!(l.selected(), Some(60));
    assert!(l.visible().contains(&60));
    // Gone: the item now nearest its place.
    l.update(&Ids(vec![5, 6]));
    assert_eq!(l.selected(), Some(1));
    l.reset();
    l.update(&moved);
    assert_eq!(l.selected(), Some(0));
}

#[test]
fn stale_data_choose_nothing_else() {
    let mut l = list(&ids(5));
    let changed = Ids(vec![9, 8]);
    assert_eq!(key(&mut l, &changed, Key::Enter), None);
    let mut l = list(&ids(5));
    // Pressed on one item, released after another took its place.
    l.event(&down(row(0)), &ids(5));
    l.update(&changed);
    assert_eq!(l.event(&up(row(0)), &changed), None);
}

#[test]
fn moving_away_or_losing_the_capture_selects_nothing() {
    let items = ids(10);
    let mut l = list(&items);
    l.event(&down(row(0)), &items);
    assert_eq!(l.event(&up(row(2)), &items), None);
    l.event(&down(row(2)), &items);
    l.event(&Event::CaptureLost, &items);
    assert_eq!(l.event(&up(row(2)), &items), None);
}

#[test]
fn wheel_low_flat_and_tall_rows() {
    let items = ids(100);
    let mut l = list(&items);
    // Positive is away from the person: towards the start, as Windows has it.
    l.event(&Event::Wheel(-1.0), &items);
    assert_eq!(l.visible(), 3..13);
    l.event(&Event::Wheel(99.0), &items);
    assert_eq!(l.visible(), 0..10);
    l.set_rect(Rect::new(0.0, 0.0, 200.0, 5.0));
    assert_eq!(l.visible(), 0..1);
    key(&mut l, &items, Key::PageDown);
    assert_eq!((l.selected(), l.visible()), (Some(1), 1..2));
    l.set_rect(Rect::default());
    assert_eq!(l.visible(), 0..0);
    key(&mut l, &items, Key::End);
    let mut two = List::two_line("");
    two.set_rect(Rect::new(0.0, 0.0, 200.0, 440.0));
    two.update(&items);
    assert_eq!((two.row_height(), two.visible()), (TALL, 0..10));
}

/// Data that shrank without a word: the old code indexed past its end.
#[test]
fn data_changed_without_update_are_noticed() {
    for k in [Key::Down, Key::Up, Key::End, Key::PageDown, Key::PageUp, Key::Home, Key::Enter] {
        let mut l = list(&ids(100));
        l.select(90, &ids(100));
        key(&mut l, &ids(3), k);
        assert!(l.selected().is_some_and(|i| i < 3));
    }
    let mut l = list(&ids(100));
    l.select(90, &ids(100));
    let mut p = Painter::new(LIGHT, 1.0, &Fake);
    l.paint(&mut p, &ids(3));
    assert_eq!((l.selected(), l.offset()), (Some(2), 0.0));
    l.paint(&mut p, &ids(0));
    assert_eq!(l.selected(), None);
}

#[test]
fn update_and_resize_leave_a_scrolled_view_alone() {
    let items = ids(100);
    let mut l = list(&items);
    l.scroll_to(50.0 * f64::from(ROW));
    l.update(&items);
    l.set_rect(Rect::new(10.0, 20.0, 300.0, 8.0 * ROW));
    assert_eq!(l.visible(), 50..58);
    // A selected row that shows is kept showing.
    l.select(57, &items);
    l.set_rect(Rect::new(10.0, 20.0, 300.0, 4.0 * ROW));
    assert_eq!(l.visible(), 54..58);
}

#[test]
fn a_vanished_item_leaves_place_and_view() {
    let mut l = list(&ids(100));
    l.scroll_to(40.0 * f64::from(ROW));
    l.select(45, &ids(100));
    let without = Ids((1..=100).filter(|&i| i != 46).collect());
    l.update(&without);
    assert_eq!((l.selected(), l.visible()), (Some(45), 40..50));
    // The one after cannot be chosen: the one before is nearest.
    let mut off = Ids((1..=45).collect());
    off.0.push(1000);
    l.update(&off);
    assert_eq!(l.selected(), Some(44));
}

#[test]
fn with_nothing_to_select_keys_scroll_and_focus_shows() {
    let items = Ids((0..40).map(|i| 1000 + 2000 * i).collect());
    let mut l = list(&items);
    l.focus = Focus::Keyboard;
    let top = |l: &mut List, k| {
        assert_eq!(key(l, &items, k), None);
        l.visible().start
    };
    assert_eq!(top(&mut l, Key::Down), 1);
    assert_eq!(top(&mut l, Key::PageDown), 11);
    assert_eq!(top(&mut l, Key::End), 30);
    assert_eq!(top(&mut l, Key::PageUp), 20);
    assert_eq!(top(&mut l, Key::Up), 19);
    assert_eq!(top(&mut l, Key::Home), 0);
    let mut p = Painter::new(LIGHT, 1.0, &Fake);
    l.paint(&mut p, &items);
    let ringed = |s: &Shape| matches!(s, Shape::Frame { rect, .. } if *rect == l.rect());
    assert!(p.finish().iter().any(ringed));
}

#[test]
fn wheel_step_hover_and_nonsense() {
    let items = ids(100);
    let mut l = list(&items);
    l.event(&Event::Move(row(2).0, row(2).1), &items);
    l.wheel = WheelStep::Rows(5);
    l.event(&Event::Wheel(-1.0), &items);
    assert_eq!((l.visible().start, l.press.hover), (5, Some(8)));
    l.wheel = WheelStep::Page;
    l.event(&Event::Wheel(-1.0), &items);
    assert_eq!(l.visible().start, 15);
    for n in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        for e in [Event::Wheel(n), Event::Move(n, 0.0), Event::Down(0.0, n)] {
            assert_eq!(l.event(&e, &items), None);
        }
        l.set_rect(Rect { x: n, y: 0.0, w: 10.0, h: 10.0 });
    }
    assert_eq!((l.visible().start, l.press.hover, l.rect().h), (15, Some(18), 10.0 * ROW));
}

#[test]
fn rows_points_and_offset_are_open_to_the_caller() {
    let items = ids(100);
    let mut l = list(&items);
    l.scroll_to(2.0 * f64::from(ROW));
    assert_eq!(l.offset(), 2.0 * f64::from(ROW));
    assert_eq!(l.row_at(row(0).0, row(0).1), Some(2));
    assert_eq!(l.row_rect(2).map(|r| (r.y, r.h)), Some((20.0, ROW)));
    assert_eq!((l.row_rect(100), l.row_at(0.0, 0.0)), (None, None));
}

/// Any event, any change of the data with or without saying so, any size, any order.
/// Indexing past the end of `Ids` panics.
#[test]
fn random_use_never_reaches_past_the_data() {
    for seed in 1..=60u64 {
        let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut next = move |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % n
        };
        let mut items = ids(20);
        let mut l = if seed % 2 == 0 { List::new("") } else { List::two_line("").with_action("新增") };
        let coords = [-5.0, 0.0, 15.0, 40.0, 100.0, 299.0, 5000.0, f32::NAN, f32::INFINITY];
        let keys = [Key::Up, Key::Down, Key::Home, Key::End, Key::PageUp, Key::PageDown, Key::Enter, Key::Tab];
        let mut p = Painter::new(LIGHT, 1.0, &Fake);
        for _ in 0..600 {
            let (x, y) = (coords[next(9) as usize], coords[next(9) as usize]);
            match next(16) {
                0 => {
                    let n = [0, 1, 2, 9, 30, 200][next(6) as usize];
                    let base = next(50);
                    items = Ids((base..base + n).map(|i| if next(4) == 0 { 1000 + 2000 * i } else { i }).collect());
                }
                1 => l.update(&items),
                2 => l.set_rect(Rect::new(0.0, 0.0, x, y)),
                3 => drop(l.event(&Event::Move(x, y), &items)),
                4 => drop(l.event(&Event::Down(x, y), &items)),
                5 => drop(l.event(&Event::DoubleClick(x, y), &items)),
                6 => drop(l.event(&Event::Up(x, y), &items)),
                7 => drop(l.event(&Event::Wheel(x - 40.0), &items)),
                8 | 9 => drop(l.event(&Event::Key(keys[next(8) as usize]), &items)),
                10 => drop(l.event(&Event::CaptureLost, &items)),
                11 => drop(l.event(&Event::Leave, &items)),
                12 => l.select(next(300) as usize, &items),
                13 => l.scroll_to(f64::from(x) * 7.0),
                14 => l.reset(),
                _ => {
                    l.paint(&mut p, &items);
                    assert!(l.selected().is_none_or(|i| i < items.count()));
                    assert!(l.offset() >= 0.0 && l.offset().is_finite());
                }
            }
        }
    }
}

#[test]
fn a_long_name_keeps_its_end() {
    let width = |s: &str| Fake.measure(s, Font::Body, None).0;
    let name = "二〇二六年第四季度跨部門工作會議紀錄與後續追蹤事項彙整.docx";
    let at = |s: &str| name.find(s).map(|a| a..a + s.len()).unwrap();
    let (short, marked) = elide_middle(name, &[at("二〇"), at("docx"), at("部門")], 200.0, width);
    assert!(short.starts_with("二〇") && short.ends_with("彙整.docx") && short.contains('…'), "{short}");
    assert!(width(&short) <= 200.0);
    let shown: Vec<&str> = marked.iter().map(|m| &short[m.clone()]).collect();
    assert_eq!(shown, ["二〇", "docx"]);
    assert_eq!(elide_middle("短.txt", &[], 200.0, width).0, "短.txt");
    for w in [0.0, 5.0, 40.0] {
        let (s, m) = elide_middle(name, std::slice::from_ref(&(0..name.len())), w, width);
        assert!(s.contains('…') && m.iter().all(|m| s.get(m.clone()).is_some()), "{s}");
    }
    assert!(elide_middle(&"a".repeat(100_000), &[], 100.0, width).0.len() < 40);
}

fn texts(l: &mut List, items: &dyn Items) -> Vec<(String, bool)> {
    let mut p = Painter::new(LIGHT, 1.0, &Fake);
    l.paint(&mut p, items);
    let text = |s| match s {
        Shape::Text(t) => Some((t.text().to_string(), t.is_sensitive())),
        _ => None,
    };
    p.finish().into_iter().filter_map(text).collect()
}

#[test]
fn what_an_empty_list_says_can_change() {
    let none = ids(0);
    let mut l = list(&none);
    l.set_empty("讀取中", None);
    assert_eq!(texts(&mut l, &none), [("讀取中".to_string(), false)]);
    l.set_empty("沒有結果", Some("清除搜尋"));
    assert_eq!(texts(&mut l, &none).len(), 2);
    assert_eq!(click(&mut l, &none, (160.0, 20.0 + 8.0 + ROW + 4.0)), Some(ListAction::EmptyAction));
}

struct Secret;
impl Items for Secret {
    fn count(&self) -> usize {
        1
    }
    fn id(&self, _: usize) -> u64 {
        1
    }
    fn row(&self, _: usize) -> Row {
        let word = String::from("秘密");
        Row { text: word.clone(), detail: word.clone(), trailing: word, sensitive: true, ..Row::default() }
    }
}

#[test]
fn a_sensitive_row_is_marked_so_and_stays_out_of_debug() {
    let mut l = List::new("");
    l.set_rect(Rect::new(0.0, 0.0, 300.0, 100.0));
    let drawn = texts(&mut l, &Secret);
    assert!(drawn.len() == 3 && drawn.iter().all(|t| t.1), "{drawn:?}");
    let mut card = crate::widgets::Card::new(crate::widgets::CardKind::Info, "秘密", "秘密", "秘密", vec![]);
    card.place(0.0, 0.0, 300.0, &Fake);
    let mut toast = crate::widgets::Toast::default();
    toast.show("秘密", Some("秘密"), std::time::Instant::now());
    let mut tip = crate::widgets::Tooltip::default();
    tip.over(Some((Rect::default(), "秘密")), std::time::Instant::now());
    let button = Button::new("秘密", ButtonKind::Normal);
    let all = format!("{:?}{card:?}{toast:?}{tip:?}{button:?}{l:?}", Secret.row(0));
    assert!(!all.contains('秘'), "{all}");
}

#[test]
fn a_secret_is_never_measured_or_drawn_to_be_remembered() {
    use crate::fake::NoMemory;
    let drawn = |shapes: Vec<Shape>| {
        let secret = |s: &Shape| matches!(s, Shape::Text(t) if t.text().contains('秘'));
        assert!(shapes.iter().any(secret));
        assert!(shapes.iter().all(|s| !matches!(s, Shape::Text(t) if t.text().contains('秘') && !t.is_sensitive())));
    };
    struct Long;
    impl Items for Long {
        fn count(&self) -> usize {
            1
        }
        fn id(&self, _: usize) -> u64 {
            1
        }
        fn row(&self, _: usize) -> Row {
            Row::new("秘".repeat(80)).detail("秘密").trailing("秘密").middle().sensitive()
        }
    }
    let now = std::time::Instant::now();
    let bounds = Rect::new(0.0, 0.0, 300.0, 200.0);

    let mut p = Painter::new(LIGHT, 1.0, &NoMemory);
    let mut l = List::new("");
    l.set_rect(bounds);
    l.paint(&mut p, &Long);
    drawn(p.finish());

    let mut p = Painter::new(LIGHT, 1.0, &NoMemory);
    let mut toast = crate::widgets::Toast::default();
    toast.show_sensitive("秘密", None, now);
    toast.place(bounds, &NoMemory);
    toast.paint(&mut p);
    drawn(p.finish());

    let mut p = Painter::new(LIGHT, 1.0, &NoMemory);
    let mut tip = crate::widgets::Tooltip::default();
    tip.over_sensitive(Some((Rect::default(), "秘密")), now);
    tip.paint(&mut p, bounds, now + std::time::Duration::from_secs(1));
    drawn(p.finish());
}

#[test]
fn a_double_click_opens_only_what_the_first_click_selected() {
    let mut items = ids(5);
    let mut l = list(&items);
    click(&mut l, &items, row(2));
    // Other data take the rows before the second click lands.
    items.0.iter_mut().for_each(|i| *i += 100);
    assert_eq!(l.event(&Event::DoubleClick(row(2).0, row(2).1), &items), None);
    let picked = l.event(&Event::Up(row(2).0, row(2).1), &items);
    assert!(matches!(picked, Some(ListAction::Selected(2, id)) if id == items.id(2)), "{picked:?}");
    assert_eq!(l.selected_id(), Some(items.id(2)));
}

#[test]
fn a_press_does_not_outlive_emptiness() {
    let (none, some) = (ids(0), ids(3));
    let mut l = list(&none);
    l.set_empty("", Some("新增"));
    let button = (160.0, 20.0 + 8.0 + ROW + 4.0);
    l.event(&Event::Down(button.0, button.1), &none);
    l.update(&some);
    l.update(&none);
    assert_eq!(l.event(&Event::Up(button.0, button.1), &none), None);
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "unique")]
fn shared_ids_are_caught() {
    let mut items = ids(3);
    items.0[2] = items.0[0];
    list(&items);
}
