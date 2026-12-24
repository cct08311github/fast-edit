use super::*;

/// Ids in order; odd multiples of 1000 cannot be picked.
struct Ids(Vec<u64>);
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
fn ids(n: u64) -> Ids {
    Ids((1..=n).collect())
}

/// Ten rows high, without an input box.
fn list(items: &Ids) -> CommandList {
    let mut l = CommandList::new("沒有符合的項目");
    l.set_rect(Rect::new(10.0, 20.0, 300.0, 10.0 * HEIGHT + 2.0 * PAD));
    l.update(items);
    l
}
fn key(l: &mut CommandList, items: &Ids, k: Key) -> Option<ListAction> {
    l.event(&Event::Key(k), items)
}
/// The middle of the n-th row on screen.
fn row(n: usize) -> (f32, f32) {
    (30.0, 24.0 + (n as f32 + 0.5) * HEIGHT)
}
fn click(l: &mut CommandList, items: &Ids, at: (f32, f32)) -> Option<ListAction> {
    l.event(&Event::Down(at.0, at.1), items);
    l.event(&Event::Up(at.0, at.1), items)
}

#[test]
fn empty_and_single() {
    let none = ids(0);
    let mut l = list(&none);
    assert_eq!((l.selected(), l.visible()), (None, 0..0));
    for k in [Key::Down, Key::End, Key::Enter, Key::Tab, Key::PageDown] {
        assert_eq!(key(&mut l, &none, k), None);
    }
    assert_eq!(key(&mut l, &none, Key::Escape), Some(ListAction::Dismissed));
    assert_eq!(click(&mut l, &none, row(0)), None);
    let one = ids(1);
    l.update(&one);
    assert_eq!((l.selected(), l.visible()), (Some(0), 0..1));
    assert_eq!(key(&mut l, &one, Key::Down), None);
    assert_eq!(key(&mut l, &one, Key::Enter), Some(ListAction::Picked(0)));
    assert_eq!(key(&mut l, &one, Key::Tab), Some(ListAction::Picked(0)));
    assert_eq!(click(&mut l, &one, row(3)), None);
}

#[test]
fn a_million_rows() {
    let items = ids(1_000_000);
    let mut l = list(&items);
    assert_eq!(l.visible(), 0..10);
    key(&mut l, &items, Key::End);
    // The last id is a multiple of 2000 with nothing over, so it can be picked.
    assert_eq!((l.selected(), l.visible()), (Some(999_999), 999_990..1_000_000));
    key(&mut l, &items, Key::PageUp);
    assert_eq!(l.selected(), Some(999_989));
    key(&mut l, &items, Key::Up);
    assert_eq!((l.selected(), l.visible()), (Some(999_988), 999_988..999_998));
    key(&mut l, &items, Key::Home);
    key(&mut l, &items, Key::Up);
    assert_eq!(l.selected(), Some(0));
    key(&mut l, &items, Key::PageDown);
    assert_eq!((l.selected(), l.visible()), (Some(10), 1..11));
    assert_eq!(click(&mut l, &items, row(2)), Some(ListAction::Picked(3)));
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
    assert_eq!(l.selected(), Some(1));
    let all_off = Ids(vec![1000, 3000]);
    l.update(&all_off);
    assert_eq!(l.selected(), None);
    assert_eq!(key(&mut l, &all_off, Key::Enter), None);
}

#[test]
fn the_selection_follows_its_item() {
    let mut l = list(&ids(100));
    for _ in 0..20 {
        key(&mut l, &ids(100), Key::Down);
    }
    assert_eq!(l.selected(), Some(20));
    // Item 21 moves to the front, then results grow above it, then it goes.
    let moved = Ids(vec![7, 21, 9]);
    l.update(&moved);
    assert_eq!((l.selected(), l.visible()), (Some(1), 0..3));
    let grown = Ids((100..160).chain([21]).collect());
    l.update(&grown);
    assert_eq!(l.selected(), Some(60));
    assert!(l.visible().contains(&60));
    let gone = Ids(vec![5, 6]);
    l.update(&gone);
    assert_eq!(l.selected(), Some(0));
    l.reset();
    l.update(&moved);
    assert_eq!(l.selected(), Some(0));
}

#[test]
fn stale_results_pick_nothing_else() {
    let mut l = list(&ids(5));
    let changed = Ids(vec![9, 8]);
    assert_eq!(key(&mut l, &changed, Key::Enter), None);
    // Pressed on one item, released after another took its place.
    let at = row(0);
    l.event(&Event::Down(at.0, at.1), &ids(5));
    l.update(&changed);
    assert_eq!(l.event(&Event::Up(at.0, at.1), &changed), None);
}

#[test]
fn moving_away_or_losing_the_capture_picks_nothing() {
    let items = ids(10);
    let mut l = list(&items);
    l.event(&Event::Down(row(0).0, row(0).1), &items);
    assert_eq!(l.event(&Event::Up(row(2).0, row(2).1), &items), None);
    l.event(&Event::Down(row(2).0, row(2).1), &items);
    l.event(&Event::CaptureLost, &items);
    assert_eq!(l.event(&Event::Up(row(2).0, row(2).1), &items), None);
}

#[test]
fn wheel_low_and_flat() {
    let items = ids(100);
    let mut l = list(&items);
    l.event(&Event::Wheel(1.0), &items);
    assert_eq!(l.visible(), 3..13);
    l.event(&Event::Wheel(-99.0), &items);
    assert_eq!(l.visible(), 0..10);
    l.set_rect(Rect::new(0.0, 0.0, 200.0, 2.0 * PAD + 5.0));
    assert_eq!(l.visible(), 0..1);
    key(&mut l, &items, Key::PageDown);
    assert_eq!((l.selected(), l.visible()), (Some(1), 1..2));
    l.set_rect(Rect::default());
    assert_eq!(l.visible(), 0..0);
    key(&mut l, &items, Key::End);
}

#[test]
fn the_height_and_the_input_box() {
    let mut l = CommandList::new("");
    assert_eq!((l.height(0, 8), l.height(3, 8), l.height(50, 8)), (36.0, 92.0, 232.0));
    assert_eq!(l.edit_rect(), None);
    l.input = Some(SearchInput::default());
    assert_eq!(l.height(0, 8), 36.0 + INPUT);
    l.set_rect(Rect::new(0.0, 0.0, 400.0, l.height(3, 8)));
    let edit = l.edit_rect().unwrap();
    assert!(edit.y >= 8.0 && edit.bottom() <= 36.0 && edit.w > 300.0);
    l.update(&ids(3));
    assert_eq!(l.visible(), 0..3);
}
