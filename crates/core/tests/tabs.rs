use fastedit_core::filelist;
use fastedit_core::tabs::*;
use fastedit_core::watchplan::{group, longer, unreachable, FRONT, LONGEST};

const TABS: [u64; 5] = [1, 2, 3, 4, 5];

#[test]
fn close_commands_name_the_right_tabs() {
    let clean = |t| t % 2 == 0;
    for (which, want) in [
        (Which::One, vec![3]),
        (Which::All, vec![1, 2, 3, 4, 5]),
        (Which::Others, vec![1, 2, 4, 5]),
        (Which::Left, vec![1, 2]),
        (Which::Right, vec![4, 5]),
        (Which::Unchanged, vec![2, 4]),
    ] {
        assert_eq!(chosen(which, &TABS, 2, clean), want, "{which:?}");
    }
    assert!(chosen(Which::Left, &TABS, 0, clean).is_empty() && chosen(Which::Right, &TABS, 4, clean).is_empty());
}

#[test]
fn after_closing_the_one_to_the_right_is_shown_else_to_the_left() {
    assert_eq!(survivor(&TABS, 3, &[1]), Some(3));
    assert_eq!(survivor(&TABS, 3, &[3]), Some(4));
    assert_eq!(survivor(&TABS, 3, &[3, 4]), Some(5));
    assert_eq!(survivor(&TABS, 3, &[3, 4, 5]), Some(2));
    assert_eq!(survivor(&TABS, 5, &[5, 4]), Some(3));
    assert_eq!(survivor(&TABS, 3, &TABS), None);
}

#[test]
fn stepping_goes_round_and_moving_stops_at_the_ends() {
    assert_eq!((neighbour(4, 5, false), neighbour(0, 5, true), neighbour(0, 1, true)), (0, 4, 0));
    assert_eq!([Shift::First, Shift::Last, Shift::Next, Shift::Prev].map(|s| moved(2, 5, s)), [0, 4, 3, 1]);
    assert_eq!((moved(4, 5, Shift::Next), moved(0, 5, Shift::Prev), moved(0, 1, Shift::Last)), (4, 0, 0));
}

fn used(tabs: &[u64]) -> Recent {
    let mut r = Recent::default();
    for &t in tabs {
        r.used(t);
    }
    r
}

#[test]
fn ctrl_tab_goes_through_a_fixed_order_until_ctrl_is_let_go() {
    // Latest first: 3, 2, 1.
    let mut r = used(&[1, 2, 3]);
    assert_eq!([r.step(false), r.step(false), r.step(false)], [Some(2), Some(1), Some(3)]);
    assert_eq!([r.step(false), r.step(true), r.step(true)], [Some(2), Some(3), Some(1)]);
    r.release();
    // Now 1, 3, 2: one tap goes back to where it came from, and the next returns.
    assert_eq!(r.step(false), Some(3));
    r.release();
    assert_eq!(r.step(false), Some(1));
    r.release();
    assert_eq!(r.step(true), Some(2));
    // Going elsewhere while Ctrl is down ends the round first.
    r.used(3);
    assert_eq!(r.step(false), Some(2));
}

#[test]
fn a_tab_removed_while_switching_is_not_offered() {
    let mut r = used(&[1, 2, 3, 4]);
    assert_eq!(r.step(false), Some(3));
    r.remove(4);
    assert_eq!(r.step(false), Some(2));
    r.remove(2);
    r.remove(1);
    assert_eq!(r.step(false), Some(3));
    r.remove(3);
    assert_eq!(r.step(false), None);
    r.release();
    r.add(7);
    r.add(7);
    assert_eq!(r.step(false), Some(7));
    assert_eq!(used(&[1, 2]).previous(2), Some(1));
}

fn facts(dirty: bool, saving: bool) -> Facts {
    Facts { dirty, saving, content: (0, 1) }
}

#[test]
fn closing_settles_every_tab_before_anything_is_closed() {
    let mut c = Closing::of(vec![2, 3, 4]);
    let mut tabs = vec![(1, facts(true, false)), (2, facts(false, false)), (3, facts(true, false)), (4, facts(false, true))];
    assert_eq!(c.step(tabs.clone()), Step::Ask(3));
    assert!(c.asks(3, tabs[2].1) && !c.asks(1, tabs[0].1) && !c.asks(2, tabs[1].1) && !c.asks(4, tabs[3].1));
    c.drop_changes(3, (0, 1));
    assert!(!c.asks(3, tabs[2].1));
    tabs[2].1.saving = true;
    assert_eq!(c.step(tabs.clone()), Step::Wait(3));
    tabs[2].1.saving = false;
    assert_eq!(c.step(tabs.clone()), Step::Wait(4));
    tabs[3].1 = facts(false, false);
    assert_eq!(c.step(tabs.clone()), Step::Done);
    // Changed after the answer: that content was never agreed to be dropped.
    tabs[2].1.content = (0, 2);
    assert_eq!(c.step(tabs), Step::Ask(3));
}

#[test]
fn leaving_the_program_covers_every_tab_also_new_ones() {
    let mut c = Closing::quit();
    assert!(c.is_quit() && c.covers(99));
    c.drop_changes(1, (0, 1));
    assert_eq!(c.step([(1, facts(true, false)), (2, facts(false, false))]), Step::Done);
    assert_eq!(c.step([(1, facts(true, false)), (9, facts(true, false))]), Step::Ask(9));
    // A save in an earlier tab is waited for before later ones are asked about.
    assert_eq!(c.step([(3, facts(true, true)), (9, facts(true, false))]), Step::Wait(3));
}

#[test]
fn files_are_grouped_by_drive_or_share() {
    for (path, want) in [
        (r"C:\a\b.txt", "c:"),
        (r"c:\other.txt", "c:"),
        (r"\\?\C:\a\b.txt", "c:"),
        (r"\\server\share\x\y.log", r"\\server\share"),
        (r"\\SERVER\Share\z.log", r"\\server\share"),
        (r"\\?\UNC\server\share\x.log", r"\\server\share"),
        (r"\\?\unc\Server\Share\x.log", r"\\server\share"),
        ("//server/share/x", r"\\server\share"),
        (r"\\server\other\x", r"\\server\other"),
        (r"\\SeRveR", r"\\server"),
        ("//?/UNC/Server/", r"\\server"),
        (r"D:\", "d:"),
        (r"\\.\D:\file", "d:"),
        (r"\\.\UNC\Server\Share\file", r"\\server\share"),
        (r"\\Server\\Share\file", r"\\server\share"),
    ] {
        assert_eq!(group(path), want, "{path}");
    }
}

#[test]
fn waiting_for_a_server_grows_up_to_half_a_minute() {
    let mut wait = FRONT;
    let mut seen = vec![];
    for _ in 0..7 {
        wait = longer(wait);
        seen.push(wait.as_secs());
    }
    assert_eq!(seen, [2, 4, 8, 16, 30, 30, 30]);
    assert_eq!(wait, LONGEST);
    assert_eq!(longer(std::time::Duration::MAX), LONGEST);
    assert!(unreachable(53) && unreachable(121) && !unreachable(2) && !unreachable(3) && !unreachable(5));
    for code in [15, 55, 1167, 1225, 1236] {
        assert!(unreachable(code), "disconnected device {code}");
    }
}

#[test]
fn chosen_files_are_read_from_the_dialog_buffer() {
    let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    let read = |s: &str| {
        let b = wide(s);
        filelist::chosen(&b).iter().map(|(d, n)| (String::from_utf16_lossy(d), n.map(String::from_utf16_lossy))).collect::<Vec<_>>()
    };
    assert_eq!(read("X:\\dir\\a.txt\0\0junk"), [("X:\\dir\\a.txt".to_string(), None)]);
    let many = read("X:\\dir\0a.txt\0乙.log\0\0old\0");
    assert_eq!(many, [("X:\\dir".into(), Some("a.txt".into())), ("X:\\dir".into(), Some("乙.log".into()))]);
    assert!(read("\0\0").is_empty());
}

#[test]
fn many_tabs_behind_are_looked_at_less_often() {
    use fastedit_core::watchplan::{behind, BACK, GAP};
    assert_eq!((behind(0), behind(1), behind(44)), (BACK, BACK, BACK));
    for n in [50, 200, 5000] {
        // A second holds no more than about nine of them, plus the one on screen.
        let each = behind(n);
        assert!(each > BACK && n as f64 / each.as_secs_f64() <= 9.0, "{n}: {each:?}");
    }
    assert!(GAP.as_secs_f64() * 9.0 >= 1.0);
}

#[test]
fn only_a_change_is_news() {
    use fastedit_core::watchplan::news;
    let mut told = None;
    assert!(!news(&mut told, None));
    assert!(news(&mut told, Some("changed")));
    assert!(!news(&mut told, Some("changed")));
    assert!(news(&mut told, Some("removed")));
    assert!(news(&mut told, None) && told.is_none());
}

#[test]
fn spellings_of_one_path_are_the_same() {
    use fastedit_core::filelist::same_path;
    assert!(same_path(r"C:\Data\A.txt", "c:/data/a.TXT"));
    assert!(same_path(r"C:\É\Ａ.txt", "c:/é/ａ.TXT"));
    assert!(!same_path(r"C:\É\Ａ.txt", "c:/é/a.TXT"));
    assert!(same_path(r"\\?\C:\a", r"c:\A"));
    assert!(same_path(r"\\?\UNC\Server\Share\a", r"\\server\share\A"));
    assert!(!same_path(r"C:\a", r"D:\a") && !same_path(r"C:\a", r"C:\a.txt"));
}

#[test]
fn a_spelling_conflict_is_not_proof_of_identity_or_a_unicode_normalization() {
    use fastedit_core::filelist::{one_file, same_path};
    let (first, second) = (r"C:\dir\A.txt", r"C:\dir\a.txt");
    assert!(same_path(first, second));
    let (first, second) = (r"\Device\HarddiskVolume1\dir\A.txt", r"\Device\HarddiskVolume1\dir\a.txt");
    assert_eq!(one_file(Some(false), first, second), Some(false));
    assert_eq!(one_file(None, first, second), None);
    for (first, second) in [
        (r"C:\dir\K.txt", r"C:\dir\k.txt"),
        (r"C:\dir\İ.txt", "C:\\dir\\i\u{307}.txt"),
        (r"C:\dir\ß.txt", r"C:\dir\ss.txt"),
        (r"C:\dir\É.txt", "C:\\dir\\e\u{301}.txt"),
    ] {
        assert!(!same_path(first, second), "{first} vs {second}");
    }
}

#[test]
fn a_copied_disk_is_not_mistaken_for_the_original() {
    use fastedit_core::filelist::one_file;
    let one = r"\Device\HarddiskVolume1\a\f.txt";
    let link = r"\Device\HarddiskVolume1\b\link.txt";
    let clone = r"\Device\HarddiskVolume2\a\f.txt";
    let share = r"\Device\Mup\server\share\a\f.txt";
    // Identity and serial can both repeat on a copied disk.
    assert_eq!(one_file(Some(true), one, clone), Some(false));
    assert_eq!(one_file(Some(true), one, link), Some(true));
    assert_eq!(one_file(Some(true), one, one), Some(true));
    assert_eq!(one_file(Some(true), share, r"\Device\Mup\SERVER\Share\other"), Some(true));
    // Another road to the same file cannot be ruled out.
    assert_eq!(one_file(Some(true), share, one), None);
    assert_eq!(one_file(Some(true), share, r"\Device\Mup\10.0.0.1\share\a\f.txt"), None);
    assert_eq!(one_file(Some(false), one, clone), Some(false));
    assert_eq!(one_file(None, one, share), None);
    assert_eq!(one_file(None, share, share), Some(true));
}

#[test]
fn batch_closing_spares_pinned_tabs_and_a_direct_close_does_not() {
    let pinned = |t| t <= 2;
    for (which, at, want) in [
        (Which::One, 0, vec![1]),
        (Which::All, 2, vec![3, 4, 5]),
        (Which::Others, 2, vec![4, 5]),
        (Which::Unpinned, 2, vec![3, 4, 5]),
        (Which::Left, 3, vec![3]),
        (Which::Right, 0, vec![3, 4, 5]),
        (Which::Unchanged, 2, vec![4]),
    ] {
        let mut gone = chosen(which, &TABS, at, |t| t % 2 == 0);
        spare_pinned(which, &mut gone, pinned);
        assert_eq!(gone, want, "{which:?}");
    }
}

#[test]
fn pinned_and_other_tabs_keep_to_their_own_places() {
    assert_eq!((zone(true, 2, 5), zone(false, 2, 5)), (0..2, 2..5));
    assert_eq!((zone(true, 0, 0), zone(false, 0, 3)), (0..0, 0..3));
}

#[test]
fn a_server_named_in_short_and_in_full_is_one_and_no_other_alias_is() {
    use fastedit_core::filelist::one_file;
    let at = |server: &str| format!(r"\Device\Mup\{server}\share\Dir\f.txt");
    let same = |a: &str, b: &str| one_file(Some(true), &at(a), &at(b));
    assert_eq!(same("files", "FILES.example.test"), Some(true));
    assert_eq!(same("Files.example.test", "files"), Some(true));
    for (a, b) in [
        ("files", "other.example.test"),
        ("files", "filesx.example.test"),
        ("files.example.test", "files.other.test"),
        ("files", "archive"),
        ("10", "10.0.0.1"),
        ("files", "10.0.0.1"),
        ("fe80--1", "fe80--1.ipv6-literal.net"),
        ("localhost", "files"),
        ("example", "files.example.test"),
    ] {
        assert_eq!(same(a, b), None, "{a} {b}");
    }
    // Only with share and path the same as well.
    let short = at("files");
    // A matching first label never supplies a missing identity or a
    // spelling match for the in-memory list of names.
    let full = at("files.example.test");
    assert_eq!(one_file(None, &short, &full), None);
    assert_eq!(one_file(None, &full, &short), None);
    assert!(!filelist::same_path(r"\\files\share\Dir\f.txt", r"\\files.example.test\share\Dir\f.txt"));
    assert_eq!(one_file(Some(true), &short, r"\Device\Mup\files.example.test\other\Dir\f.txt"), None);
    assert_eq!(one_file(Some(true), &short, r"\Device\Mup\files.example.test\share\f.txt"), None);
    assert_eq!(one_file(Some(false), &short, &full), Some(false));
    assert_eq!(one_file(Some(false), &full, &short), Some(false));
}

#[test]
fn server_names_are_not_redirector_prefixes_and_different_ids_win() {
    use fastedit_core::filelist::one_file;
    let a = r"\Device\Mup\AlphaRedirector\share\file";
    let b = r"\Device\Mup\BetaRedirector\share\file";
    assert_eq!(one_file(None, a, b), None);
    assert_eq!(one_file(Some(true), a, b), None);
    assert_eq!(one_file(Some(false), a, b), Some(false));
    assert_eq!(one_file(Some(false), a, a), Some(false));
}

#[test]
fn a_mapped_drive_spelled_with_its_redirector_is_the_share() {
    use fastedit_core::filelist::one_file;
    let plain = r"\Device\Mup\server\share\a\f.txt";
    let link = r"\Device\Mup\server\share\b\link.txt";
    for mapped in [
        r"\Device\Mup\;LanmanRedirector\;X:000000000004ae1b\server\share\a\f.txt",
        r"\Device\Mup\;X:000000000004ae1b\SERVER\Share\a\f.txt",
        r"\Device\LanmanRedirector\;X:000000000004ae1b\server\share\a\f.txt",
        r"\Device\Mup\LanmanRedirector\server\share\a\f.txt",
    ] {
        // One path, so one file, whether or not there are identities.
        assert_eq!(one_file(None, mapped, plain), Some(true), "{mapped}");
        assert_eq!(one_file(Some(true), mapped, link), Some(true), "{mapped}");
        assert_eq!(one_file(Some(true), mapped, r"\Device\Mup\other\share\a\f.txt"), None);
        assert_eq!(one_file(Some(true), mapped, r"\Device\HarddiskVolume1\a\f.txt"), None);
    }
}

#[test]
fn identity_requires_complete_device_paths_and_preserves_case_sensitive_tails() {
    use filelist::one_file;
    for invalid in [
        "", " ", "not a device", r"\Device\", r"\Device\\file", r"\Device\Volume",
        r"\Device\Volume\", r"\Device\Mup", r"\Device\Mup\host", r"\Device\Mup\host\share",
        r"\Device\Mup\host\\file", r"\Device\LanmanRedirector\;X:12\\share\file",
        r"\Device\Mup\ \share\file", r"\Device\Mup\host\ \file", r"\Device\Volume\dir\",
    ] {
        assert_eq!(one_file(None, invalid, invalid), None, "{invalid}");
        assert_eq!(one_file(Some(true), invalid, invalid), None, "{invalid}");
        assert_eq!(one_file(Some(false), invalid, invalid), Some(false));
    }
    for base in [r"\Device\HarddiskVolume2", r"\Device\Mup\server\share"] {
        let upper = format!(r"{base}\Dir\A");
        let lower = format!(r"{base}\dir\a");
        assert_eq!(one_file(None, &upper, &lower), None);
        assert_eq!(one_file(Some(true), &upper, &lower), Some(true));
        assert_eq!(one_file(None, &upper, &upper.replace("Device", "DEVICE")), Some(true));
    }
}

#[test]
fn closing_the_cycled_tab_does_not_promote_an_unseen_neighbour() {
    let mut r = used(&[4, 3, 2, 1]);
    assert_eq!(r.step(false), Some(2));
    r.remove(2);
    r.used(4);
    assert_eq!(r.oldest_first().collect::<Vec<_>>(), [3, 1, 4]);
    assert_eq!(r.step(false), Some(1));

    for removed in [1, 3, 4] {
        let mut r = used(&[4, 3, 2, 1]);
        assert_eq!(r.step(false), Some(2));
        r.remove(removed);
        r.release();
        assert_eq!(r.oldest_first().last(), Some(2));
    }
    let mut r = used(&[4, 3, 2, 1]);
    assert_eq!(r.step(true), Some(4));
    r.remove(4);
    r.release();
    assert_eq!(r.oldest_first().collect::<Vec<_>>(), [3, 2, 1]);
}
