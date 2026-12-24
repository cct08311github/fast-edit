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
fn a_name_that_cannot_be_laid_out_keeps_its_place_in_the_row() {
    let mut a = app(3);
    UNLAID.set(Some("b.txt".into()));
    for (i, name) in ["a.txt", "b.txt", "c.txt"].into_iter().enumerate() {
        a.tabs[i].buf.path = Some(name.into());
    }
    a.lay_strip();
    let ids: Vec<u64> = a.strip.items.iter().map(|i| i.id).collect();
    assert_eq!(ids, a.tabs.iter().map(|t| t.id).collect::<Vec<_>>());
    assert!(a.strip.items[1].text.is_none() && a.strip.items[2].text.is_some());
    let (x, y, _) = a.strip.rect_of(ids[2]).expect("in sight");
    assert_eq!(a.strip.hit(x + 10.0, y + 14.0), Some(Hit::Tab(ids[2])));
    UNLAID.set(None);
}
