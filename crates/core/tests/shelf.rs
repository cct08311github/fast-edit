use fastedit_core::shelf::{fits, Content, RecentFiles, Shelf, CLOSED, KEPT_BYTES, KEPT_DOC, KEPT_DOCS, RECENT};
use std::path::{Path, PathBuf};

fn drain<T>(mut s: Shelf<T>) -> Vec<(T, Content)> {
    std::iter::from_fn(move || s.pop()).collect()
}
fn kept(n: usize) -> Content {
    Content::Kept(vec![7; n])
}

#[test]
fn closed_tabs_come_back_last_first() {
    let mut s = Shelf::default();
    assert!(s.is_empty() && s.pop().is_none());
    s.push(1, Content::Disk);
    s.push(2, kept(3));
    assert_eq!(drain(s), [(2, kept(3)), (1, Content::Disk)]);
    let mut s = Shelf::default();
    s.push(1, kept(3));
    s.clear();
    assert!(s.is_empty());
}

#[test]
fn failed_reopens_do_not_block_drafts_or_undo_a_clear() {
    let mut s = Shelf::default();
    let generation = s.generation();
    s.push(1, kept(4));
    s.retry(2, true, generation);
    assert_eq!(s.pop(), Some((1, kept(4))));
    assert_eq!(s.pop(), Some((2, Content::Lost)));
    s.clear();
    s.retry(3, false, generation);
    assert!(s.is_empty());
    for n in 0..CLOSED {
        s.push(n, Content::Disk);
    }
    s.retry(CLOSED, false, s.generation());
    assert_eq!(drain(s).len(), CLOSED);
}

#[test]
fn only_so_many_documents_keep_their_content() {
    let mut s = Shelf::default();
    s.push(0, Content::Disk);
    for i in 1..=KEPT_DOCS + 2 {
        s.push(i, kept(1));
    }
    let all = drain(s);
    assert_eq!(all.len(), KEPT_DOCS + 3);
    assert_eq!(all.iter().filter(|(_, c)| *c == kept(1)).count(), KEPT_DOCS);
    // The oldest are still remembered, so that nothing older answers for them.
    assert_eq!(all.iter().rev().take(3).map(|(t, c)| (*t, c)).collect::<Vec<_>>(), [(0, &Content::Disk), (1, &Content::Lost), (2, &Content::Lost)]);
}

#[test]
fn the_bytes_kept_have_a_limit_for_each_and_for_all() {
    let mut s = Shelf::default();
    for i in 1..=5 {
        s.push(i, kept(KEPT_DOC));
    }
    assert_eq!(KEPT_BYTES, 4 * KEPT_DOC);
    let all = drain(s);
    assert_eq!(all.iter().map(|t| t.1 == Content::Lost).collect::<Vec<_>>(), [false, false, false, false, true]);
    // More than one may be is not kept, and pushes nothing else out.
    let mut s = Shelf::default();
    s.push(1, kept(KEPT_DOC));
    s.push(2, kept(KEPT_DOC + 1));
    let all = drain(s);
    assert!(all[0] == (2, Content::Lost) && all[1].1 == kept(KEPT_DOC));
}

#[test]
fn what_would_be_kept_is_known_before_copying() {
    let max = KEPT_DOC as u64;
    assert_eq!(fits([max + 1, 1, max]), [false, true, true]);
    // Once one does not fit, older ones would be pushed out by it in turn.
    assert_eq!(fits([max, max, max, max - 1, 2, 1]), [true, true, true, true, false, false]);
    assert_eq!(fits([0; 12]).iter().filter(|k| **k).count(), KEPT_DOCS);
    let sizes = [1, 0, 3, 1, 4, 1, 5, 9, 2, 6, 5, 3];
    let mut shelf = Shelf::default();
    for size in sizes.into_iter().rev() {
        shelf.push(size, kept(size as usize));
    }
    let actual: Vec<_> = drain(shelf).into_iter().map(|(_, c)| matches!(c, Content::Kept(_))).collect();
    assert_eq!(fits(sizes), actual);
}

#[test]
fn the_number_of_closed_tabs_has_a_limit_which_spares_content() {
    let mut s = Shelf::default();
    s.push(0, kept(1));
    for i in 1..=CLOSED {
        s.push(i, Content::Disk);
    }
    let all = drain(s);
    assert_eq!(all.len(), CLOSED);
    assert_eq!((all[CLOSED - 1].0, all[CLOSED - 2].0), (0, 2));
}

#[test]
fn recent_files_are_newest_first_without_repeats() {
    let mut r = RecentFiles::default();
    let names = |r: &RecentFiles| r.files.iter().map(|p| p.to_string_lossy().into_owned()).collect::<Vec<_>>();
    r.add(Path::new(r"X:\a\one.txt"));
    r.add(Path::new(r"X:\a\two.txt"));
    r.add(Path::new(r"x:/A/ONE.txt"));
    assert_eq!(names(&r), [r"x:/A/ONE.txt", r"X:\a\two.txt"]);
    for i in 0..RECENT {
        r.add(&PathBuf::from(format!("{i}")));
    }
    // The longest unused are dropped first.
    assert_eq!((r.files.len(), names(&r)[0].as_str(), names(&r)[RECENT - 1].as_str()), (RECENT, "9", "0"));
    r.files.clear();
    assert!(r.files.is_empty() && r.on);
    r.add(Path::new("a"));
    r.set_on(false);
    r.add(Path::new("b"));
    assert!(r.files.is_empty());
    r.set_on(true);
    r.add(Path::new("b"));
    assert_eq!(names(&r), ["b"]);
}

#[test]
fn restored_content_stays_unsaved_until_written() {
    use fastedit_core::{Document, EditKind, Enc, Snapshot, Source};
    let mut d = Document::new(Snapshot::from_source(Source::from_bytes(b"abc".to_vec(), Enc::Utf8), Enc::Utf8));
    d.unsaved();
    assert!(d.dirty());
    d.edit(0, 0, b"x", 0, EditKind::Single);
    d.undo(0);
    assert!(d.dirty());
    d.saved(d.revision());
    assert!(!d.dirty());
}

#[test]
fn recent_names_keep_distinct_letters_that_lowercase_to_the_same_string() {
    let mut files = RecentFiles::default();
    let names = [r"C:\test\K.txt", r"C:\test\k.txt", r"C:\test\İ.txt", "C:\\test\\i\u{307}.txt"];
    for name in names {
        files.add(Path::new(name));
    }
    assert_eq!(files.files, names.into_iter().rev().map(PathBuf::from).collect::<Vec<_>>());
    files.add(Path::new(r"C:\test\K.txt"));
    assert_eq!(files.files.len(), 4);
    assert_eq!(files.files[0], Path::new(r"C:\test\K.txt"));
    assert_eq!(files.files[3], Path::new(r"C:\test\K.txt"));
}

#[test]
fn clearing_recent_invalidates_old_requests_even_across_a_disable_and_enable() {
    let mut files = RecentFiles::default();
    let first = files.generation();
    let path = Path::new("kept");
    files.add_if_current(path, first);
    assert_eq!(files.files, [path]);
    files.clear();
    let second = files.generation();
    files.add_if_current(path, first);
    assert!(files.files.is_empty());
    files.add_if_current(path, second);
    assert_eq!(files.files, [path]);
    files.set_on(false);
    let while_off = files.generation();
    files.set_on(true);
    for stale in [first, second, while_off] {
        files.add_if_current(path, stale);
        assert!(files.files.is_empty());
    }
    files.add_if_current(path, files.generation());
    assert_eq!(files.files, [path]);
}
