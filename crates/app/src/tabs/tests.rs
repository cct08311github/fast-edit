//! Layout is redone only when it has to be, and what a point hits.
use super::*;
use crate::app::App;
use fastedit_core::EditKind;
use windows::Win32::Foundation::HWND;

fn app(n: usize) -> App {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for _ in 1..n {
        a.add_tab();
    }
    a.size = (800, 600);
    a.lay_strip();
    a
}

#[test]
fn typing_does_not_lay_out_again_but_names_tabs_and_width_do() {
    let mut a = app(3);
    let was = a.strip.version;
    a.here().push(crate::edit::Cmd::Insert("x".into(), EditKind::Typing));
    a.activate_at(2);
    a.lay_strip();
    assert_eq!(a.strip.version, was);
    a.tabs[1].buf.path = Some("a.txt".into());
    a.lay_strip();
    assert_eq!(a.strip.version, was + 1);
    a.add_tab();
    a.lay_strip();
    a.size = (640, 600);
    a.lay_strip();
    assert_eq!(a.strip.version, was + 3);
}

#[test]
fn many_tabs_take_five_rows_and_the_one_shown_is_in_sight() {
    let mut a = app(200);
    assert_eq!(a.strip.height(), 5.0 * ROW);
    for i in [199, 0, 100] {
        a.activate_at(i);
        a.lay_strip();
        let (x, y, w) = a.strip.rect_of(a.id()).expect("in sight");
        assert!(w > 0.0 && x + w <= 800.0 && y < 5.0 * ROW);
    }
    // The wheel moves the rows and leaves the tab where it is.
    let id = a.id();
    a.strip.scroll(-1000);
    a.lay_strip();
    assert!(a.strip.rect_of(id).is_none() && a.strip.rect_of(a.tabs[0].id).is_some());
}

#[test]
fn a_point_hits_the_tab_its_cross_or_the_space_beside() {
    let a = app(2);
    let first = a.tabs[0].id;
    let (x, y, w) = a.strip.rect_of(first).unwrap();
    assert_eq!(a.strip.hit(x + 10.0, y + 14.0), Some(Hit::Tab(first)));
    assert_eq!(a.strip.hit(x + w - 14.0, y + 14.0), Some(Hit::Close(first)));
    assert_eq!(a.strip.hit(790.0, 14.0), Some(Hit::Blank));
    assert_eq!(a.strip.hit(10.0, ROW + 1.0), None);
    assert_eq!(a.strip.hit(-5.0, -5.0), None);
}

#[test]
fn a_short_window_shows_fewer_rows_and_keeps_room_for_text() {
    let mut a = app(200);
    a.size = (800, 200);
    a.activate_at(150);
    a.lay_strip();
    assert_eq!(a.strip.height(), 2.0 * ROW);
    let (x, y, _) = a.strip.rect_of(a.id()).expect("in sight");
    assert_eq!(a.strip.hit(x + 10.0, y + 14.0), Some(Hit::Tab(a.id())));
    assert_eq!(a.strip.hit(10.0, 2.0 * ROW + 1.0), None);
    assert_eq!(a.head(), 2.0 * ROW);
    a.find_open = Some(false);
    a.lay_strip();
    assert_eq!(a.strip.height(), ROW);
    assert!(a.strip.rect_of(a.id()).is_some());
    a.size = (800, 60);
    a.lay_strip();
    assert_eq!(a.strip.height(), ROW);
}

#[test]
fn an_estimated_ellipsis_is_drawn_once_but_never_cached_as_exact() {
    let mut a = app(2);
    let name = format!("{}.txt", "長檔名".repeat(25));
    a.tabs[1].buf.path = Some(name.clone().into());
    UNLAID.set(Some(name.clone()));
    a.lay_strip();
    UNLAID.set(None);
    let key = (name, None);
    assert!(a.strip.items[1].text.is_some());
    assert!(!a.strip.cache.contains_key(&key));
    assert!(!a.strip.all_laid_out(&a.tabs) && a.strip.retry_after.is_some());
    a.strip.retry_after = Some(Instant::now());
    a.lay_strip();
    assert!(a.strip.cache.contains_key(&key));
    assert!(a.strip.all_laid_out(&a.tabs) && a.strip.retry_after.is_none());
}

#[test]
fn retrying_a_wider_label_keeps_the_active_tab_in_sight_in_both_modes() {
    for single in [false, true] {
        let mut a = app(2);
        let name = "MMMMMMMMMM.txt";
        a.tabs[0].buf.path = Some(name.into());
        a.tabs[1].buf.path = Some("a".into());
        a.strip.set_single(single);
        UNLAID.set(Some(name.to_owned()));
        a.strip.update(&a.tabs, 1, 200.0, 1, &a.gfx);
        UNLAID.set(None);
        let active = a.tabs[1].id;
        let before = a.strip.rect_of(active).unwrap();
        assert!(a.strip.retry_after.is_some() && a.strip.items[0].text.is_none());
        a.strip.retry_after = Some(Instant::now());
        a.strip.update(&a.tabs, 1, 200.0, 1, &a.gfx);
        let (x, y, w) = a.strip.rect_of(active).unwrap();
        assert!(x >= 0.0 && x + w <= a.strip.view() && y == 0.0);
        assert_ne!((x, y, w), before);
        assert_eq!(a.strip.hit(x + 1.0, y + 2.0), Some(Hit::Tab(active)));
    }
}

#[test]
fn retrying_a_label_does_not_undo_wheel_or_drag_scrolling() {
    struct Reset(Option<String>);
    impl Drop for Reset {
        fn drop(&mut self) { UNLAID.set(self.0.take()); }
    }
    for single in [false, true] {
        let mut a = app(100);
        let _reset = Reset(UNLAID.replace(Some("missing.txt".into())));
        a.tabs[1].buf.path = Some("missing.txt".into());
        a.strip.single = single;
        a.activate_at(0);
        a.lay_strip();
        a.strip.scroll(1000);
        let before = (a.strip.first, a.strip.offset);
        for _ in 0..2 {
            assert!(a.strip.retry_after.is_some());
            a.strip.retry_after = Some(Instant::now());
            a.lay_strip();
            assert!(a.strip.rect_of(a.id()).is_none());
            assert_eq!((a.strip.first, a.strip.offset), before);
        }
        a.strip.reveal_again();
        a.lay_strip();
        assert!(a.strip.rect_of(a.id()).is_some());
    }
}

#[test]
fn a_name_that_cannot_be_laid_out_keeps_its_place_in_the_row() {
    struct Restore(Option<String>);
    impl Drop for Restore {
        fn drop(&mut self) {
            UNLAID.set(self.0.take());
        }
    }
    let mut a = app(3);
    let fail = Restore(UNLAID.replace(Some("b.txt".into())));
    for (i, name) in ["a.txt", "b.txt", "c.txt"].into_iter().enumerate() {
        a.tabs[i].buf.path = Some(name.into());
    }
    a.lay_strip();
    let ids: Vec<u64> = a.strip.items.iter().map(|i| i.id).collect();
    assert_eq!(ids, a.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
    assert!(a.strip.items[1].text.is_none() && a.strip.items[2].text.is_some());
    let (x, y, _) = a.strip.rect_of(ids[2]).expect("in sight");
    assert_eq!(a.strip.hit(x + 10.0, y + 14.0), Some(Hit::Tab(ids[2])));
    let initial = a.strip.version;
    assert!(a.strip.retry_after.is_some());
    a.strip.retry_after = Some(Instant::now() + Duration::from_secs(60));
    for _ in 0..3 {
        a.lay_strip();
    }
    assert_eq!(a.strip.version, initial);
    a.strip.retry_after = Some(Instant::now());
    a.lay_strip();
    assert_eq!(a.strip.version, initial + 1);
    assert!(a.strip.items[1].text.is_none() && a.strip.retry_after.is_some());
    drop(fail);
    a.strip.retry_after = Some(Instant::now());
    a.lay_strip();
    assert!(a.strip.items.iter().all(|t| t.text.is_some()) && a.strip.retry_after.is_none());
    a.lay_strip();
    assert_eq!(a.strip.version, initial + 2);
}

/// Where the button goes down on a tab, and where its middle is, in pixels.
fn middle(a: &App, i: usize) -> (i32, i32) {
    let (x, y, w) = a.strip.rect_of(a.tabs[i].id).expect("in sight");
    ((x + w / 2.0) as i32, (y + ROW / 2.0) as i32)
}
fn drag(a: &mut App, i: usize, to: (i32, i32)) -> Option<(u64, usize)> {
    let tab = a.tabs[i].id;
    let from = middle(a, i);
    a.activate(tab);
    a.strip.drag.press(tab, from);
    a.strip.drag.motion(to, (4, 4));
    a.lay_strip();
    a.strip.take_drop()
}
fn put(a: &mut App, tab: u64, gap: usize) {
    a.drop_tab(tab, gap);
    a.lay_strip();
}
fn ids(a: &App) -> Vec<u64> {
    a.tabs.iter().map(|t| t.id).collect()
}

#[test]
fn a_drag_marker_survives_resizing_below_its_margins() {
    use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;

    let hwnd = gfx::test_window(800, 600);
    let mut a = App::new(hwnd, 96.0).unwrap();
    for _ in 1..4 {
        a.add_tab();
    }
    a.tab_mut().buf.opening = 1; // Do not trigger background cleanup.
    a.push(crate::edit::Cmd::Insert("文字".into(), EditKind::Single));
    let original = ids(&a);
    for single in [false, true] {
        a.strip.set_single(single);
        for dpi in [96.0, 120.0, 192.0] {
            a.dpi = dpi;
            a.size = (800, 600);
            a.lay_strip();
            a.strip.drag.press(original[0], (40, 14));
            assert!(a.strip.drag.motion((0, 14), (4, 4)));
            for px in [800, 56, 28, 27, 4, 3, 2, 1, 800] {
                a.size.0 = px;
                a.gfx.resize(px, a.size.1);
                a.paint();
                assert!(a.frame_complete, "single={single}, dpi={dpi}, width={px}");
                let width = (px as f32 * 96.0 / dpi - if single { LIST } else { 0.0 }).max(1.0);
                let marker = a.strip.drop_marker().unwrap();
                assert_eq!(marker, ((width / 2.0).min(2.0), 0.0), "single={single}, dpi={dpi}, width={px}");
            }
            assert!(a.strip.cancel_drag());
            assert!(a.strip.drop_marker().is_none());
            assert_eq!(ids(&a), original);
            let doc = &a.tab().buf.doc;
            assert!(doc.dirty());
            assert_eq!(doc.snapshot().read(0, doc.snapshot().len(), crate::view::UI).unwrap(), "文字".as_bytes());
        }
    }
    // The first ordinary tab cannot move before a pinned one. Its
    // first legal gap can lie beyond the right of a narrow single row.
    a.tabs[0].mark.pinned = true;
    a.dpi = 96.0;
    a.strip.set_single(true);
    a.strip.drag.press(original[1], (180, 14));
    for px in [56, 28, 27, 25, 24, 3, 1, 56] {
        a.size.0 = px;
        a.gfx.resize(px, a.size.1);
        assert!(a.strip.drag.motion((px as i32 - 1, 14), (4, 4)));
        a.paint();
        assert!(a.frame_complete);
        let width = a.strip.view();
        assert_eq!(a.strip.drop_marker(), Some((width - (width / 2.0).min(2.0), 0.0)));
        assert_eq!(a.strip.drop.unwrap().index, 1);
    }
    assert!(a.strip.cancel_drag());
    assert_eq!(ids(&a), original);
    drop(a);
    // SAFETY: all resources using this hidden window have been dropped.
    unsafe { DestroyWindow(hwnd) }.unwrap();
}

#[test]
fn a_tab_is_dragged_between_others_and_stays_on_screen() {
    let mut a = app(4);
    let t = ids(&a);
    let (x, y, w) = a.strip.rect_of(t[2]).unwrap();
    let (tab, gap) = drag(&mut a, 0, ((x + w) as i32 - 2, y as i32 + 14)).expect("a place to drop");
    assert_eq!((tab, gap), (t[0], 3));
    put(&mut a, tab, gap);
    assert_eq!((ids(&a), a.id()), (vec![t[1], t[2], t[0], t[3]], t[0]));
    // Let go where it was: nothing moves.
    let here = middle(&a, 1);
    let (tab, gap) = drag(&mut a, 1, (here.0 + 8, here.1)).unwrap();
    put(&mut a, tab, gap);
    assert_eq!(ids(&a), [t[1], t[2], t[0], t[3]]);
}

#[test]
fn letting_go_outside_the_tabs_moves_nothing() {
    let mut a = app(3);
    let t = ids(&a);
    for to in [(-10, 14), (900, 14), (100, -5), (100, 300)] {
        assert_eq!(drag(&mut a, 0, to), None, "{to:?}");
        assert!(a.strip.drag.dragging().is_none() && !a.strip.has_drop());
    }
    assert_eq!(ids(&a), t);
}

#[test]
fn a_pinned_tab_and_the_others_do_not_pass_each_other() {
    let mut a = app(4);
    let t = ids(&a);
    a.toggle_pin(t[0]);
    a.toggle_pin(t[1]);
    a.lay_strip();
    let far = middle(&a, 3);
    let (tab, gap) = drag(&mut a, 0, (far.0 + 20, far.1)).unwrap();
    assert_eq!(gap, 2);
    put(&mut a, tab, gap);
    assert_eq!(ids(&a), [t[1], t[0], t[2], t[3]]);
    a.lay_strip();
    let (tab, gap) = drag(&mut a, 3, (1, 14)).unwrap();
    assert_eq!(gap, 2);
    put(&mut a, tab, gap);
    assert_eq!(ids(&a), [t[1], t[0], t[3], t[2]]);
    // A gap from outside the zone is held to it all the same.
    put(&mut a, t[2], 0);
    assert_eq!(ids(&a), [t[1], t[0], t[2], t[3]]);
}

#[test]
fn a_drag_whose_tab_is_closed_behind_its_back_ends() {
    let mut a = app(3);
    let gone = a.tabs[1].id;
    let from = middle(&a, 1);
    a.strip.drag.press(gone, from);
    a.strip.drag.motion((from.0 + 60, from.1), (4, 4));
    a.lay_strip();
    assert!(a.strip.has_drop());
    a.remove_tabs(&[gone], a.id());
    a.lay_strip();
    assert!(a.strip.drag.dragging().is_none() && !a.strip.has_drop());
    assert_eq!(a.strip.take_drop(), None);
}

#[test]
fn an_edge_of_the_rows_scrolls_only_when_there_is_more() {
    let mut a = app(200);
    let bottom = 5.0 * ROW;
    let id = a.tabs[0].id;
    a.activate(id);
    a.lay_strip();
    a.strip.drag.press(id, middle(&a, 0));
    a.strip.drag.motion((300, 2), (4, 4));
    a.lay_strip();
    assert_eq!(a.strip.edge, 0);
    a.strip.drag.motion((300, bottom as i32 - 2), (4, 4));
    a.lay_strip();
    assert_eq!(a.strip.edge, 1);
    a.strip.scroll(1);
    a.lay_strip();
    a.strip.drag.motion((300, 2), (4, 4));
    a.lay_strip();
    assert_eq!(a.strip.edge, -1);
    assert!(a.strip.cancel_drag() && a.strip.edge == 0);
}

#[test]
fn a_single_row_scrolls_to_the_tab_shown_and_ends_with_the_list() {
    let mut a = app(40);
    a.toggle_rows();
    a.lay_strip();
    assert_eq!(a.strip.height(), ROW);
    let view = 800.0 - LIST;
    for i in [39, 0, 20] {
        a.activate_at(i);
        a.lay_strip();
        let (x, _, w) = a.strip.rect_of(a.id()).expect("in sight");
        assert!(x >= 0.0 && x + w <= view + 0.5, "{i}: {x} {w}");
        assert_eq!(a.strip.hit(x + 10.0, 14.0), Some(Hit::Tab(a.id())));
    }
    assert_eq!(a.strip.hit(view + 2.0, 14.0), Some(Hit::List));
    // The wheel moves the row and leaves the tab where it is.
    a.strip.scroll(-1000);
    a.lay_strip();
    assert!(a.strip.rect_of(a.id()).is_none() && a.strip.rect_of(a.tabs[0].id).is_some());
    // A dragged tab held at the right end scrolls on.
    let first = a.tabs[0].id;
    a.strip.drag.press(first, middle(&a, 0));
    a.strip.drag.motion((view as i32 - 2, 14), (4, 4));
    a.lay_strip();
    assert!(a.strip.edge == 1 && a.strip.has_drop());
    a.strip.cancel_drag();
    a.toggle_rows();
    a.lay_strip();
    assert!(a.strip.height() > ROW);
}

#[test]
fn the_list_names_every_tab_and_ticks_the_one_shown() {
    let mut a = app(3);
    a.tabs[1].buf.path = Some("R&D.txt".into());
    a.toggle_pin(a.tabs[0].id);
    let list = a.tab_list();
    assert_eq!(list.len(), 3);
    assert!(list[0].1.ends_with("（釘選）") && list[1].1 == "R&&D.txt");
    assert_eq!(list.iter().map(|t| t.2).collect::<Vec<_>>(), [true, false, false]);
}

#[test]
fn a_tab_scrolled_away_can_be_brought_back_into_sight() {
    for single in [false, true] {
        let mut a = app(200);
        if single {
            a.toggle_rows();
        }
        a.activate_at(0);
        a.lay_strip();
        a.strip.scroll(1000);
        a.lay_strip();
        assert!(a.strip.rect_of(a.id()).is_none());
        a.strip.reveal_again();
        a.lay_strip();
        assert!(a.strip.rect_of(a.id()).is_some());
    }
}

#[test]
fn empty_and_stale_selections_can_be_laid_out_and_revealed_again() {
    let mut a = app(8);
    a.strip.update(&[], 0, 0.0, 0, &a.gfx);
    assert_eq!(a.strip.rows(), 0);
    assert_eq!(a.strip.hit(0.0, 0.0), None);
    a.strip.update(&a.tabs, 7, 1.0, 1, &a.gfx);
    assert_eq!(a.strip.first, 7);
    a.strip.scroll(i64::MIN);
    a.strip.update(&a.tabs, usize::MAX, 1.0, 1, &a.gfx);
    assert_eq!(a.strip.first, 0);
    a.strip.update(&a.tabs, 7, 1.0, 1, &a.gfx);
    assert_eq!(a.strip.first, 7);
}

#[test]
fn scrolling_by_extreme_steps_stops_at_either_end() {
    let mut a = app(8);
    a.strip.update(&a.tabs, 1, 1.0, 1, &a.gfx);
    assert_eq!(a.strip.first, 1);
    a.strip.scroll(i64::MAX);
    assert_eq!(a.strip.first, 7);
    a.strip.scroll(i64::MIN);
    assert_eq!(a.strip.first, 0);
}

#[test]
fn the_tip_tracks_the_file_status_and_draws_in_a_narrow_window() {
    let (h, _window) = gfx::owned_test_window(320, 200);
    let mut a = App::new(h, 96.0).unwrap();
    a.size = (320, 200);
    a.tab_mut().buf.opening = 1;
    a.tab_mut().buf.path = Some(r"C:\FastEdit-test\example.txt".into());
    a.strip.tip_for = Some(a.id());
    a.lay_strip();
    a.strip.update_tip(&a.tabs, &a.gfx);
    let name = a.tab().full_name();
    assert_eq!(a.strip.tip.as_ref().unwrap().text, name);
    let editable = a.strip.frame(&a.tabs, 0, true);
    a.tab_mut().buf.read_only = true;
    a.strip.update_tip(&a.tabs, &a.gfx);
    assert_eq!(a.strip.tip.as_ref().unwrap().text, format!("{name}\n唯讀"));
    let locked = a.strip.frame(&a.tabs, 0, true);
    assert!(locked != editable && locked.badges[0].locked);
    a.tab_mut().buf.read_only = false;
    a.strip.update_tip(&a.tabs, &a.gfx);
    assert_eq!(a.strip.tip.as_ref().unwrap().text, name);
    assert!(a.strip.frame(&a.tabs, 0, true) == editable);
    a.tab_mut().buf.external = Some("檔案已變更");
    a.tab_mut().buf.locked = true;
    for width in [128, 32, 1, 320] {
        a.size.0 = width;
        a.gfx.resize(width, a.size.1);
        a.paint();
        assert!(a.frame_complete, "width={width}");
        let tip = a.strip.tip.as_ref().unwrap();
        assert_eq!(tip.text, format!("{name}\n檔案已變更\n唯讀"));
        assert_eq!(tip.room, (width as f32 - 24.0).max(80.0));
        let (x, y, w, height) = a.strip.tip_rect().unwrap();
        assert!(x >= 0.0 && y >= ROW && w > 0.0 && height > 0.0 && x + w <= width as f32);
    }
    a.strip.update_tip(&[], &a.gfx);
    assert!(a.strip.tip.is_none() && a.strip.tip_rect().is_none());
}
