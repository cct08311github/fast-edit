use fastedit_core::tabstrip::*;
use fastedit_core::theme::{contrast, LIGHT};

#[test]
fn tabs_fill_rows_without_overlapping() {
    for n in 0..=200 {
        let widths: Vec<f32> = (0..n).map(|i| 64.0 + (i * 37 % 180) as f32).collect();
        for available in [1.0, 50.0, 64.0, 300.0, 1000.0, 5000.0] {
            let places = layout(&widths, available);
            assert_eq!(places.len(), n);
            assert_eq!(rows(&places) == 0, n == 0);
            for (i, p) in places.iter().enumerate() {
                assert!(p.width > 0.0 && p.x >= 0.0 && p.x + p.width <= available, "{n} {available} {p:?}");
                assert_eq!(p.width, widths[i].min(available));
                if i > 0 {
                    let q = places[i - 1];
                    let same_row = p.row == q.row && p.x == q.x + q.width;
                    // A new row only when the tab would not have fitted.
                    let next_row = p.row == q.row + 1 && p.x == 0.0 && q.x + q.width + p.width > available;
                    assert!(same_row || next_row, "{q:?} {p:?}");
                }
            }
        }
    }
}

#[test]
fn the_shown_tab_is_scrolled_into_view() {
    assert_eq!(MAX_ROWS, 5);
    // All rows fit: never scrolled.
    let five = MAX_ROWS;
    assert_eq!((reveal(0, 4, 5, five), clamp_scroll(3, 4, five)), (0, 0));
    assert_eq!((reveal(0, 7, 20, five), reveal(10, 2, 20, five), reveal(5, 7, 20, five)), (3, 2, 5));
    assert_eq!((reveal(0, 19, 20, five), clamp_scroll(99, 20, five)), (15, 15));
    // A short window shows fewer, and the same rules hold.
    assert_eq!((reveal(0, 7, 20, 1), reveal(9, 2, 20, 2), clamp_scroll(99, 20, 1)), (7, 2, 19));
}

#[test]
fn a_short_window_keeps_most_of_itself_for_text() {
    assert_eq!(rows_for(-50.0, 28.0), 1);
    assert_eq!(rows_for(0.0, 28.0), 1);
    assert_eq!(rows_for(139.0, 28.0), 1);
    assert_eq!(rows_for(140.0, 28.0), 2);
    assert_eq!(rows_for(5000.0, 28.0), MAX_ROWS);
    for height in (70..2000).map(|h| h as f32) {
        assert!(rows_for(height, 28.0) as f32 * 28.0 <= height * 0.4 + 0.01 || rows_for(height, 28.0) == 1);
    }
}

#[test]
fn a_press_that_was_lost_does_nothing() {
    let mut p = Press::default();
    p.down(Some(1));
    assert_eq!((p.held(), p.up(Some(1)), p.up(Some(1))), (Some(1), Some(1), None));
    p.down(Some(1));
    assert_eq!(p.up(Some(2)), None);
    p.down(Some(1));
    p.lost();
    assert_eq!(p.up(Some(1)), None);
    p.down(Some(1));
    p.down(None);
    assert_eq!(p.up(Some(1)), None);
}

/// Wide for Chinese and full-width forms, narrow for the rest, nothing for accents.
fn measure(s: &str) -> f32 {
    s.chars()
        .map(|c| match c as u32 {
            0x0300..=0x036F | 0x200D | 0xFE0F => 0.0,
            0x2E80..=0x9FFF | 0xF900..=0xFAFF | 0xFF00..=0xFF60 | 0x20000.. => 12.0,
            _ => 7.0,
        })
        .sum()
}

#[test]
fn a_long_name_keeps_its_start_and_end() {
    assert_eq!(elide("a.txt", 100.0, &measure), "a.txt");
    for name in [
        "quarterly-report-of-everything-that-happened-2026-12-24.log",
        "這是一個很長很長的繁體中文檔案名稱紀錄第十二版.txt",
        "这是一个很长很长的简体中文文件名称记录第十二版.txt",
        "ＦＵＬＬＷＩＤＴＨ　全形字元混合半形ａｂｃ.csv",
        "𠀋𠀋𠀋𠀋𠀋𠀋𠀋𠀋𠀋𠀋𠀋𠀋.txt",
    ] {
        for max in [0.0, 12.0, 30.0, 80.0, 150.0, 220.0] {
            let got = elide(name, max, &measure);
            assert!(got == "…" || measure(&got) <= max, "{name} {max}: {got}");
            let (head, tail) = got.split_once('…').unwrap_or((&got, ""));
            assert!(name.starts_with(head) && name.ends_with(tail), "{got}");
            if max >= 150.0 && got != name {
                assert!(head.chars().count() >= 3 && tail.ends_with(&name[name.len() - 4..]), "{got}");
                // Nothing more would have fitted.
                assert!(measure(&got) > max - 24.0, "{got}");
            }
        }
    }
}

#[test]
fn a_cut_never_parts_what_is_one_character() {
    let family = "👨\u{200D}👩\u{200D}👧";
    let accented = "e\u{301}";
    let flag = "🇹🇼";
    let kana = "か\u{3099}";
    let variant = "葛\u{E0100}";
    let thumb = "👍\u{1F3FD}";
    let hangul = "\u{1112}\u{1161}\u{11AB}";
    let arabic = "\u{647}\u{670}\u{6D6}";
    let bengali = "\u{995}\u{9BF}";
    let parts = [family, accented, flag, kana, variant, thumb, hangul, arabic, bengali];
    let name = parts.concat().repeat(5);
    assert_eq!(clusters(&name), parts.repeat(5));
    for max in 0..400 {
        let got = elide(&name, max as f32, &measure);
        for side in got.split('…') {
            assert!(clusters(side).iter().all(|c| parts.contains(c)), "{max}: {got:?}");
        }
    }
}

#[test]
fn the_same_name_gets_the_folder_that_tells_it_apart() {
    let paths = [
        Some(r"X:\one\logs\app.log"),
        Some(r"X:\two\logs\app.log"),
        Some(r"X:\two\other\APP.log"),
        Some(r"X:\one\readme.txt"),
        None,
        Some(r"app.log"),
    ];
    let got = folders(&paths);
    let got: Vec<Option<&str>> = got.iter().map(Option::as_deref).collect();
    assert_eq!(got, [Some(r"one\logs"), Some(r"two\logs"), Some("other"), None, None, None]);
    let nested = folders(&[Some(r"a\log"), Some(r"Other\A\LOG")]);
    assert_eq!(nested, [Some("a".to_string()), Some(r"Other\A".to_string())]);
    // The very same path twice still gets something.
    let twice = folders(&[Some(r"X:\a\f"), Some(r"X:\a\f")]);
    assert_eq!(twice, [Some(r"X:\a".to_string()), Some(r"X:\a".to_string())]);
}

#[test]
fn the_folder_does_not_push_the_name_away() {
    let name = "an-extremely-long-name-of-a-log-file-2026.log";
    let folder = "an-equally-long-folder-name-somewhere";
    let got = label(name, Some(folder), 220.0, &measure);
    assert!(measure(&got) <= 220.0, "{got}");
    let (n, f) = got.split_once(" · ").unwrap();
    assert!(n.ends_with(".log") && n.starts_with("an-") && f.contains('…'), "{got}");
    assert_eq!(label("a.log", Some("one"), 220.0, &measure), "a.log · one");
}

#[test]
fn colours_keep_their_contrast() {
    assert!((contrast(0x000000, 0xFFFFFF) - 21.0).abs() < 0.01 && contrast(0x777777, 0x777777) == 1.0);
    let t = &LIGHT;
    let tabs = [t.tab, t.tab_hover, t.tab_pressed];
    let mut text = vec![
        (t.ink, t.page), (t.ink, t.selection), (t.ink, t.bar), (t.faint, t.page), (t.faint, t.gutter),
        (t.tab_ink_shown, t.tab_shown), (t.tip_ink, t.tip),
    ];
    text.extend(tabs.map(|bg| (t.tab_ink, bg)));
    for (fg, bg) in text {
        assert!(contrast(fg, bg) >= 4.5, "text {fg:06X} on {bg:06X}: {:.2}", contrast(fg, bg));
    }
    let mut marks = vec![(t.accent, t.tab_shown), (t.accent_idle, t.tab_shown), (t.mark, t.close_hover), (t.mark, t.close_pressed)];
    for bg in [t.tab, t.tab_hover, t.tab_pressed, t.tab_shown] {
        marks.extend([(t.unsaved, bg), (t.alert, bg), (t.mark, bg)]);
    }
    for (fg, bg) in marks {
        assert!(contrast(fg, bg) >= 3.0, "mark {fg:06X} on {bg:06X}: {:.2}", contrast(fg, bg));
    }
}

#[test]
fn tag_colours_stand_out_and_differ_from_one_another() {
    assert_eq!(LIGHT.tag.len(), fastedit_core::tabs::COLORS as usize);
    let apart = |a: u32, b: u32| [16, 8, 0].iter().map(|s| ((a >> s & 0xFF) as i32 - (b >> s & 0xFF) as i32).pow(2)).sum::<i32>();
    for (i, &tag) in LIGHT.tag.iter().enumerate() {
        for bg in [LIGHT.tab, LIGHT.tab_hover, LIGHT.tab_pressed, LIGHT.tab_shown, LIGHT.strip] {
            assert!(contrast(tag, bg) >= 3.0, "tag {tag:06X} on {bg:06X}: {:.2}", contrast(tag, bg));
        }
        // Not to be mistaken for another, or for the bar of the tab on screen.
        for &other in LIGHT.tag[i + 1..].iter().chain([&LIGHT.accent, &LIGHT.accent_idle]) {
            assert!(apart(tag, other) > 60 * 60, "{tag:06X} {other:06X}");
        }
    }
}

/// Rows of three tabs each, 100 wide.
fn three_to_a_row(n: usize) -> Vec<Place> {
    layout(&vec![100.0; n], 300.0)
}

#[test]
fn a_dragged_tab_goes_between_the_tabs_nearest_the_pointer() {
    let places = three_to_a_row(7);
    let at = |row, x| {
        let g = gap(&places, row, x, 0..7);
        (g.index, g.row, g.x)
    };
    assert_eq!(at(0, -20.0), (0, 0, 0.0));
    assert_eq!(at(0, 49.0), (0, 0, 0.0));
    assert_eq!(at(0, 50.0), (1, 0, 100.0));
    // The end of one row and the start of the next: the same gap, shown where the pointer is.
    assert_eq!(at(0, 299.0), (3, 0, 300.0));
    assert_eq!(at(1, 10.0), (3, 1, 0.0));
    // Past the last tab, and below the last row.
    assert_eq!(at(2, 250.0), (7, 2, 100.0));
    assert_eq!(at(9, 250.0), (7, 2, 100.0));
    assert_eq!(gap(&[], 0, 5.0, 0..0).index, 0);
}

#[test]
fn a_dragged_tab_stays_among_its_own_kind() {
    let places = three_to_a_row(7);
    // Pinned are the first two; the rest may not come before them, nor they after.
    for (row, x) in [(0, 0.0), (0, 140.0), (1, 140.0), (2, 90.0)] {
        assert!(gap(&places, row, x, 0..2).index <= 2);
        assert!(gap(&places, row, x, 2..7).index >= 2);
    }
    let held = gap(&places, 2, 90.0, 0..2);
    assert_eq!((held.index, held.row, held.x), (2, 0, 200.0));
    let held = gap(&places, 0, 0.0, 2..7);
    assert_eq!((held.index, held.row, held.x), (2, 0, 200.0));
    let held = gap(&places, 0, 0.0, 4..7);
    assert_eq!((held.index, held.row, held.x), (4, 1, 100.0));
}

#[test]
fn a_shrinking_tab_list_bounds_the_drag_zone() {
    let places = three_to_a_row(4);
    assert_eq!(gap(&places, 0, 0.0, 5..8), Gap { index: 4, row: 1, x: 100.0 });
    assert_eq!(gap(&[], 3, 200.0, 2..5), Gap { index: 0, row: 0, x: 0.0 });
    let end = 1;
    assert_eq!(gap(&places, 1, 40.0, 3..end), Gap { index: 1, row: 0, x: 100.0 });
}

#[test]
fn dropping_counts_the_place_the_tab_left() {
    // Either side of where it was, nothing moves.
    assert_eq!((dropped(2, 2), dropped(2, 3)), (2, 2));
    assert_eq!((dropped(2, 0), dropped(2, 5), dropped(0, 1), dropped(0, 7)), (0, 4, 0, 6));
}

#[test]
fn the_edges_of_the_tabs_scroll_them() {
    assert_eq!([-5.0, 0.0, 7.0, 8.0, 71.0, 72.0, 200.0].map(|y| edge(y, 80.0, 8.0)), [-1, -1, -1, 0, 0, 1, 1]);
    // A band too short for both edges is split between them.
    assert_eq!([2.0, 6.0].map(|y| edge(y, 10.0, 8.0)), [-1, 1]);
}

#[test]
fn a_single_row_scrolls_just_far_enough() {
    // 1,000 long, 300 shown.
    let show = |offset, x| reveal_offset(offset, x, 100.0, 1000.0, 300.0);
    assert_eq!((show(0.0, 0.0), show(0.0, 150.0), show(0.0, 250.0), show(0.0, 900.0)), (0.0, 0.0, 50.0, 700.0));
    assert_eq!((show(500.0, 200.0), show(500.0, 600.0)), (200.0, 500.0));
    // Wider than what shows: its start.
    assert_eq!(reveal_offset(0.0, 200.0, 100.0, 1000.0, 50.0), 200.0);
    assert_eq!((clamp_offset(-5.0, 1000.0, 300.0), clamp_offset(900.0, 1000.0, 300.0), clamp_offset(40.0, 100.0, 300.0)), (0.0, 700.0, 0.0));
}

#[test]
fn menu_text_is_shortened_and_keeps_its_ampersands() {
    assert_eq!(menu_text("R&D.txt", 40), "R&&D.txt");
    let long = menu_text(&format!("X:\\{}\\end.txt", "資料".repeat(60)), 30);
    assert!(long.chars().count() <= 30 && long.starts_with("X:\\") && long.ends_with("end.txt"), "{long}");
}

#[test]
fn a_narrow_tab_has_a_single_placeholder_if_the_folder_will_not_fit() {
    for max in [-3.0, 0.0, 1.0, 7.0, 12.0, 25.0, 34.0] {
        let got = label("報告.txt", Some("daily"), max, &measure);
        assert!(got == "…" || measure(&got) <= max, "{max}: {got}");
    }
}
