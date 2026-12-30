use super::*;

#[test]
fn a_long_bold_match_leaves_the_detail_clear_in_a_single_line_row() {
    use crate::paint::{Measure, Shape};
    use crate::theme::LIGHT;
    struct Sample;
    impl Items for Sample {
        fn count(&self) -> usize { 1 }
        fn id(&self, _: usize) -> u64 { 1 }
        fn row(&self, _: usize) -> Row {
            let text = "measurement".repeat(5);
            let matched = std::iter::once(0..text.len()).collect();
            Row { text, matched, detail: "secondary".into(), ..Row::default() }
        }
    }
    impl Measure for Sample {
        fn measure(&self, s: &str, font: Font, _: Option<f32>) -> (f32, f32) {
            (s.len() as f32 * 7.0, font.line())
        }
        fn text_width(&self, text: &Text) -> f32 {
            text.text.len() as f32 * if text.marked.is_empty() { 7.0 } else { 7.5 }
        }
    }
    let mut list = List::new("");
    list.set_rect(Rect::new(0.0, 0.0, 700.0, 96.0));
    list.update(&Sample);
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let mut p = Painter::new(LIGHT, scale, &Sample);
        list.paint(&mut p, &Sample);
        let shapes = p.finish();
        let mut texts = shapes.iter().filter_map(|s| if let Shape::Text(t) = s { Some(t) } else { None });
        let title = texts.next().unwrap();
        let detail = texts.next().unwrap();
        assert_eq!(detail.text, "secondary");
        assert!(!title.marked.is_empty());
        let bold = title.text.len() as f32 * 7.5;
        assert!(title.rect.w >= bold);
        assert!(title.rect.x + bold <= detail.rect.x);
        assert!(title.rect.right() <= detail.rect.x);
    }
}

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
    l.set_rect(Rect::new(10.0, 20.0, 300.0, 10.0 * HEIGHT));
    l.update(items);
    l
}
fn key(l: &mut List, items: &Ids, k: Key) -> Option<ListAction> {
    l.event(&Event::Key(k), items)
}
/// The middle of the n-th row on screen.
fn row(n: usize) -> (f32, f32) {
    (30.0, 20.0 + (n as f32 + 0.5) * HEIGHT)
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
    assert_eq!(key(&mut l, &one, Key::Enter), Some(ListAction::Activated(0)));
    assert_eq!(key(&mut l, &one, Key::Tab), None);
    assert_eq!(click(&mut l, &one, row(3)), None);
}

#[test]
fn a_click_selects_and_a_double_click_opens() {
    let items = ids(10);
    let mut l = list(&items);
    l.focus = Focus::Keyboard;
    assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Selected(2)));
    assert_eq!(l.focus, Focus::Pointer);
    assert_eq!(l.event(&Event::DoubleClick(row(2).0, row(2).1), &items), Some(ListAction::Activated(2)));
    assert_eq!(l.event(&up(row(2)), &items), None);
    assert_eq!(key(&mut l, &items, Key::Down), Some(ListAction::Selected(3)));
    assert_eq!(l.focus, Focus::Keyboard);
}

#[test]
fn the_button_of_an_empty_list() {
    let none = ids(0);
    let mut l = List::new("還沒有筆記").with_action("新增筆記");
    l.set_rect(Rect::new(0.0, 0.0, 300.0, 200.0));
    l.update(&none);
    let at = (150.0, 8.0 + HEIGHT + 10.0);
    assert_eq!(click(&mut l, &none, at), Some(ListAction::EmptyAction));
    assert_eq!(key(&mut l, &none, Key::Enter), Some(ListAction::EmptyAction));
    // With items again, the button is not there to press.
    let some = ids(10);
    l.update(&some);
    assert_eq!(click(&mut l, &some, at), Some(ListAction::Selected(1)));
}

#[test]
fn the_empty_action_shows_keyboard_focus_until_the_next_pointer_press() {
    use crate::paint::{Measure, Shape};
    use crate::theme::LIGHT;
    struct Fixed;
    impl Measure for Fixed {
        fn measure(&self, _: &str, font: Font, _: Option<f32>) -> (f32, f32) {
            (50.0, font.line())
        }
    }
    let items = ids(0);
    let mut l = List::new("空白").with_action("新增");
    l.set_rect(Rect::new(0.0, 0.0, 300.0, 200.0));
    l.update(&items);
    let ring = |l: &List| {
        let mut p = Painter::new(LIGHT, 1.0, &Fixed);
        l.paint(&mut p, &items);
        p.finish().iter().any(|s| matches!(s, Shape::Frame { color, width, .. } if *color == LIGHT.accent && *width == 2.0))
    };
    key(&mut l, &items, Key::Down);
    assert_eq!(l.focus, Focus::None);
    l.focus = Focus::Pointer;
    assert!(!ring(&l));
    assert_eq!(key(&mut l, &items, Key::Enter), Some(ListAction::EmptyAction));
    assert_eq!(l.focus, Focus::Keyboard);
    assert!(ring(&l));
    l.event(&Event::Down(-1.0, 0.0), &items);
    assert!(ring(&l));
    assert_eq!(click(&mut l, &items, (150.0, 45.0)), Some(ListAction::EmptyAction));
    assert_eq!(l.focus, Focus::Pointer);
    assert!(!ring(&l));
    key(&mut l, &items, Key::Down);
    assert!(ring(&l));
    l.event(&Event::DoubleClick(150.0, 45.0), &items);
    assert!(!ring(&l));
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
    assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Selected(3)));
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
    l.update(&Ids(vec![5, 6]));
    assert_eq!(l.selected(), Some(0));
    l.reset();
    l.update(&moved);
    assert_eq!(l.selected(), Some(0));
}

#[test]
fn stale_data_choose_nothing_else() {
    let mut l = list(&ids(5));
    let changed = Ids(vec![9, 8]);
    assert_eq!(key(&mut l, &changed, Key::Enter), None);
    // Pressed on one item, released after another took its place.
    l.event(&down(row(0)), &ids(5));
    l.update(&changed);
    assert_eq!(l.event(&up(row(0)), &changed), None);
}

#[test]
fn navigation_before_update_never_indexes_rows_that_have_gone() {
    let full = ids(50);
    for k in [Key::Down, Key::Up, Key::Home, Key::End, Key::PageUp, Key::PageDown] {
        for at in [0, 1, 49] {
            for reduced in [ids(0), ids(2), Ids(vec![1000, 2, 3000])] {
                let mut l = list(&full);
                l.select(at, &full);
                let moved = key(&mut l, &reduced, k);
                if let Some(action) = moved {
                    let ListAction::Selected(i) = action else { panic!("navigation activated a row") };
                    assert!(i < reduced.count() && reduced.enabled(i));
                    assert_eq!(l.selected(), Some(i));
                }
                if reduced.count() == 0 {
                    assert_eq!(moved, None);
                    assert_eq!(key(&mut l, &reduced, Key::Enter), None);
                }
            }
        }
    }
    let mut l = list(&full);
    assert_eq!(key(&mut l, &ids(2), Key::PageDown), Some(ListAction::Selected(1)));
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
fn disappearing_rows_cancel_drag_and_release_before_the_next_click() {
    let items = ids(100);
    for end in [up(row(3)), Event::CaptureLost] {
        let mut l = list(&items);
        let thumb = l.bar.thumb().unwrap();
        l.event(&Event::Down(thumb.x + 1.0, thumb.y + 1.0), &items);
        assert!(l.bar.dragging());
        l.update(&ids(0));
        l.event(&end, &ids(0));
        l.update(&items);
        l.event(&Event::Move(thumb.x, thumb.y + 90.0), &items);
        assert_eq!(l.visible(), 0..10);
        assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Selected(2)));
        l.event(&down(row(3)), &items);
        l.update(&ids(0));
        l.event(&end, &ids(0));
        l.update(&items);
        assert_eq!(l.event(&up(row(3)), &items), None);
    }
}

#[test]
fn refreshing_and_repositioning_preserve_a_scrolled_view() {
    let items = ids(100);
    let mut l = list(&items);
    l.event(&Event::Wheel(2.0), &items);
    l.update(&items);
    assert_eq!((l.selected(), l.visible()), (Some(0), 6..16));
    l.set_rect(l.rect());
    assert_eq!(l.visible(), 6..16);
    l.set_rect(Rect::new(20.0, 40.0, 300.0, 5.0 * HEIGHT));
    assert_eq!(l.visible(), 6..11);
    key(&mut l, &items, Key::Down);
    assert_eq!((l.selected(), l.visible()), (Some(1), 1..6));
    l.select(5, &items);
    l.set_rect(Rect::new(20.0, 40.0, 300.0, 3.0 * HEIGHT));
    assert_eq!(l.visible(), 3..6);
}

#[test]
fn updates_do_not_pull_a_scrolled_view_back_to_a_moved_selection() {
    let mut items = ids(100);
    let mut l = list(&items);
    l.event(&Event::Wheel(12.5), &items);
    let offset = l.bar.offset;
    items.0.insert(0, 150);
    l.update(&items);
    assert_eq!((l.selected(), l.bar.offset), (Some(1), offset));
    assert_eq!(items.id(1), 1);
    // When the selection disappears the first enabled row takes its place.
    items.0.remove(1);
    l.update(&items);
    assert_eq!((l.selected(), l.bar.offset), (Some(0), offset));
    key(&mut l, &items, Key::Down);
    assert_eq!((l.selected(), l.visible()), (Some(1), 1..11));
}

#[test]
fn an_intermediate_zero_height_does_not_scroll_the_list() {
    let items = ids(100);
    let mut l = list(&items);
    let rect = l.rect();
    for i in [5, 60] {
        l.select(i, &items);
        let before = l.visible();
        l.set_rect(Rect { h: 0.0, ..rect });
        assert!(l.visible().is_empty());
        l.update(&items);
        l.set_rect(rect);
        assert_eq!(l.visible(), before);
    }
}

#[test]
fn a_double_click_opens_only_the_item_of_the_first_click() {
    let (x, y) = row(0);
    let double = Event::DoubleClick(x, y);
    for remove in [false, true] {
        let mut items = ids(10);
        let mut l = list(&items);
        assert_eq!(click(&mut l, &items, row(0)), Some(ListAction::Selected(0)));
        // ReleaseCapture after WM_LBUTTONUP is normal.
        l.event(&Event::CaptureLost, &items);
        if remove {
            items.0.remove(0);
        } else {
            items.0.swap(0, 1);
        }
        l.update(&items);
        assert_eq!(l.event(&double, &items), None);
        assert_eq!(l.event(&up(row(0)), &items), Some(ListAction::Selected(0)));
        assert_eq!(l.event(&double, &items), Some(ListAction::Activated(0)));
    }
    let mut moved = ids(10);
    let mut l = list(&moved);
    assert_eq!(click(&mut l, &moved, row(0)), Some(ListAction::Selected(0)));
    l.event(&Event::CaptureLost, &moved);
    moved.0.swap(0, 1);
    l.update(&moved);
    let (x, y) = row(1);
    assert_eq!(l.event(&Event::DoubleClick(x, y), &moved), Some(ListAction::Activated(1)));

    let items = ids(3);
    let mut l = list(&items);
    // A preselected row, or a press cancelled before Up, is not a first click.
    l.event(&down(row(0)), &items);
    l.event(&Event::CaptureLost, &items);
    l.event(&up(row(0)), &items);
    assert_eq!(l.event(&double, &items), None);
    l.event(&up(row(0)), &items);
    l.reset();
    l.update(&items);
    assert_eq!(l.event(&double, &items), None);
}

#[test]
fn a_moved_row_no_longer_looks_hovered() {
    let mut items = ids(100);
    let mut l = list(&items);
    let (x, y) = row(5);
    l.event(&Event::Move(x, y), &items);
    assert_eq!(l.press.visual(6, false), Visual::Hover);
    key(&mut l, &items, Key::PageDown);
    assert_eq!(l.press.visual(6, false), Visual::Normal);
    l.event(&Event::Move(x, y), &items);
    assert_eq!(l.press.visual(7, false), Visual::Hover);
    items.0.swap(6, 7);
    l.update(&items);
    assert_eq!(l.press.visual(7, false), Visual::Normal);
}

#[test]
fn a_clipped_or_replaced_empty_action_cannot_be_clicked() {
    let none = ids(0);
    let mut l = List::new("還沒有筆記").with_action("新增筆記");
    l.set_rect(Rect::new(0.0, 0.0, 300.0, 40.0));
    l.update(&none);
    let (inside, outside) = ((150.0, 38.0), (150.0, 46.0));
    assert_eq!(click(&mut l, &none, outside), None);
    l.event(&Event::DoubleClick(outside.0, outside.1), &none);
    assert_eq!(l.event(&up(inside), &none), None);
    l.event(&down(inside), &none);
    assert_eq!(l.event(&up(outside), &none), None);
    assert_eq!(click(&mut l, &none, inside), Some(ListAction::EmptyAction));
    l.event(&down(inside), &none);
    l.update(&ids(3));
    l.update(&none);
    assert_eq!(l.event(&up(inside), &none), None);
}

#[test]
fn wheel_low_flat_and_tall_rows() {
    let items = ids(100);
    let mut l = list(&items);
    l.event(&Event::Wheel(1.0), &items);
    assert_eq!(l.visible(), 3..13);
    l.event(&Event::Wheel(-99.0), &items);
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
