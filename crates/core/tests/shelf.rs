use fastedit_core::shelf::{Content, RecentFiles, Shelf, CLOSED, KEPT_BYTES, KEPT_DOCS, RECENT};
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
    s.push(1, Content::Disk, true);
    s.push(2, kept(3), false);
    assert_eq!(drain(s), [(2, kept(3)), (1, Content::Disk)]);
}

#[test]
fn only_so_many_documents_keep_their_content() {
    let mut s = Shelf::default();
    s.push(0, Content::Disk, true);
    // The oldest has a file behind it, the next one does not.
    s.push(1, kept(1), true);
    s.push(2, kept(1), false);
    for i in 3..=KEPT_DOCS + 2 {
        s.push(i, kept(1), false);
    }
    let all = drain(s);
    assert_eq!(all.iter().filter(|(_, c)| *c == kept(1)).count(), KEPT_DOCS);
    assert_eq!(all.iter().rev().take(2).map(|(t, c)| (*t, c)).collect::<Vec<_>>(), [(0, &Content::Disk), (1, &Content::Lost)]);
    // Without a file there is nothing left of it to remember.
    assert!(all.iter().all(|(t, _)| *t != 2));
}

#[test]
fn the_bytes_kept_have_a_limit() {
    let mut s = Shelf::default();
    s.push(1, kept(KEPT_BYTES / 2), false);
    s.push(2, kept(KEPT_BYTES / 2), false);
    s.push(3, kept(1), false);
    assert_eq!(drain(s).iter().map(|t| t.0).collect::<Vec<_>>(), [3, 2]);
    // Exactly the limit is kept; more than it is not, and pushes nothing else out.
    let mut s = Shelf::default();
    s.push(1, kept(KEPT_BYTES), false);
    s.push(2, kept(KEPT_BYTES + 1), false);
    s.push(3, kept(KEPT_BYTES + 1), true);
    let all = drain(s);
    assert_eq!(all.iter().map(|t| t.0).collect::<Vec<_>>(), [3, 1]);
    assert!(all[0].1 == Content::Lost && all[1].1.eq(&kept(KEPT_BYTES)));
}

#[test]
fn the_number_of_closed_tabs_has_a_limit_which_spares_content() {
    let mut s = Shelf::default();
    s.push(0, kept(1), false);
    for i in 1..=CLOSED {
        s.push(i, Content::Disk, true);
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
