use fastedit_core::document::{trim_history, HISTORY_BYTES};
use fastedit_core::{Document, EditKind, Enc, Snapshot, Source};

fn doc(bytes: &[u8]) -> Document {
    Document::new(Snapshot::from_source(Source::from_bytes(bytes.to_vec(), Enc::Utf8), Enc::Utf8))
}

fn contents(d: &Document) -> Vec<u8> {
    let mut result = vec![];
    d.snapshot().read_into(0, d.snapshot().len(), &mut result).unwrap();
    result
}

fn append(d: &mut Document, bytes: &[u8], kind: EditKind) {
    let at = d.snapshot().len();
    d.edit(at, at, bytes, at, kind);
}

fn trim(docs: &mut [Document], active: usize, budget: u64) -> usize {
    trim_history(docs, active, budget, |d| d)
}

#[test]
fn out_of_bounds_edits_report_failure_without_touching_a_redo_branch() {
    let mut d = doc(b"abc");
    d.try_edit(1, 2, b"x", 2, EditKind::Single).unwrap();
    assert_eq!(contents(&d), b"axc");
    assert_eq!(d.undo(3), Some(2));
    let original = d.snapshot().clone();
    let state = (d.revision(), d.dirty(), d.history_bytes());
    for (a, b) in [(2, 1), (0, 4), (4, 4), (u64::MAX, u64::MAX)] {
        let err = d.try_edit(a, b, b"bad", a, EditKind::Typing).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            d.edit(a, b, b"bad", a, EditKind::Typing);
        }));
        assert!(stopped.is_err());
        assert!(d.snapshot().same_as(&original));
        assert_eq!((d.revision(), d.dirty(), d.history_bytes()), state);
        assert_eq!(contents(&d), b"abc");
    }
    assert_eq!(d.redo(2), Some(3));
    assert_eq!(contents(&d), b"axc");
}

#[test]
fn saved_bytes_are_available_only_while_their_exact_version_survives() {
    let mut d = doc(b"original");
    assert!(d.saved_snapshot().unwrap().same_as(d.snapshot()));
    append(&mut d, b" saved", EditKind::Single);
    d.saved(d.revision());
    let saved = d.snapshot().clone();
    append(&mut d, b" dirty", EditKind::Single);
    assert!(d.saved_snapshot().unwrap().same_as(&saved));
    d.undo(20).unwrap();
    d.undo(14).unwrap();
    assert!(d.saved_snapshot().unwrap().same_as(&saved));
    append(&mut d, b" new branch", EditKind::Single);
    assert!(d.saved_snapshot().is_none());
    d.saved(d.revision());
    append(&mut d, b"!", EditKind::Single);
    assert!(d.saved_snapshot().is_some());
    trim(std::slice::from_mut(&mut d), 0, 0);
    assert!(d.saved_snapshot().is_none());
    d.unsaved();
    assert!(d.saved_snapshot().is_none());
}

#[test]
fn oldest_background_steps_go_first_even_after_reordering_tabs() {
    let mut tabs = [doc(b""), doc(b""), doc(b"")];
    append(&mut tabs[0], b"a", EditKind::Single); // oldest, on screen
    append(&mut tabs[1], b"b", EditKind::Single);
    let first = tabs[1].history_bytes();
    append(&mut tabs[2], b"c", EditKind::Single);
    append(&mut tabs[1], b"d", EditKind::Single);
    tabs.swap(1, 2);
    let total: u64 = tabs.iter().map(Document::history_bytes).sum();
    assert_eq!(trim(&mut tabs, 0, total), 0);
    assert_eq!(trim(&mut tabs, 0, total - 1), 1);
    assert_eq!(tabs.iter().map(Document::history_bytes).sum::<u64>(), total - first);
    assert_eq!(trim(&mut tabs, 0, total - first - 1), 1);
    assert!(!tabs[1].has_history());
    assert_eq!(contents(&tabs[1]), b"c");
    assert!(tabs[1].dirty());
    assert_eq!(tabs[2].undo(2), Some(1));
    assert_eq!(contents(&tabs[2]), b"b");
    assert_eq!(tabs[2].undo(1), None);
    assert_eq!(tabs[0].undo(1), Some(0));
    assert!(!tabs[0].dirty());
}

#[test]
fn redo_keeps_the_nearest_steps_and_the_saved_revision() {
    let mut d = doc(b"");
    append(&mut d, b"one", EditKind::Single);
    let first = d.history_bytes();
    d.saved(d.revision());
    append(&mut d, b" two", EditKind::Single);
    let second = d.history_bytes() - first;
    append(&mut d, b" three", EditKind::Single);
    let total = d.history_bytes();
    assert_eq!(d.undo(13), Some(7));
    assert_eq!(d.undo(7), Some(3));
    assert!(!d.dirty());
    assert_eq!(d.history_bytes(), total);
    let before = d.snapshot().clone();
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, second), 2);
    assert!(d.snapshot().same_as(&before));
    assert!(!d.dirty());
    assert_eq!(d.undo(3), None);
    assert_eq!(d.redo(3), Some(7));
    assert_eq!(contents(&d), b"one two");
    assert!(d.dirty());
    assert_eq!(d.redo(7), None);
    assert_eq!(d.undo(7), Some(3));
    assert!(!d.dirty());
    assert_eq!(d.history_bytes(), second);
}

#[test]
fn undo_then_branch_releases_only_the_discarded_redos() {
    let mut d = doc(b"");
    append(&mut d, b"a", EditKind::Single);
    let first = d.history_bytes();
    append(&mut d, &[b'x'; 32_768], EditKind::Single);
    d.saved(d.revision());
    append(&mut d, b"b", EditKind::Single);
    assert!(d.undo(32_770).is_some());
    assert!(!d.dirty());
    assert!(d.undo(32_769).is_some());
    append(&mut d, b"c", EditKind::Single);
    assert!(d.dirty());
    assert_eq!(d.redo(2), None);
    assert!(d.history_bytes() < 32_768);
    let remaining = d.history_bytes() - first;
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, remaining), 1);
    assert_eq!(d.history_bytes(), remaining);
    assert_eq!(d.undo(2), Some(1));
    assert_eq!(contents(&d), b"a");
    assert_eq!(d.undo(1), None);
    assert!(d.dirty());
}

#[test]
fn typing_and_deleting_charge_the_whole_group_but_not_every_intermediate_path() {
    let mut d = doc(b"");
    for _ in 0..4096 {
        append(&mut d, b"t", EditKind::Typing);
    }
    let typed = d.history_bytes();
    assert!((4096..32_768).contains(&typed));
    d.saved(d.revision());
    for i in (1..=4096).rev() {
        d.edit(i - 1, i, b"", i, EditKind::Deleting);
    }
    let deleted = d.history_bytes() - typed;
    assert!((4096..32_768).contains(&deleted));
    assert_eq!(d.undo(0), Some(4096));
    assert!(!d.dirty());
    assert_eq!(contents(&d), vec![b't'; 4096]);
    assert_eq!(d.undo(4096), Some(0));
    assert_eq!(d.undo(0), None);
    assert_eq!(d.history_bytes(), typed + deleted);
    assert_eq!(d.redo(0), Some(4096));
    assert_eq!(d.redo(4096), Some(0));
    assert!(d.snapshot().is_empty());
}

#[test]
fn even_empty_steps_have_cost_and_single_replacement_charges_both_sides() {
    let mut d = doc(b"");
    append(&mut d, b"", EditKind::Single);
    let fixed = d.history_bytes();
    assert!(fixed > 0);
    let mut d = doc(b"");
    append(&mut d, &[b'x'; 20_000], EditKind::Single);
    d.saved(d.revision());
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, 0), 1);
    d.edit(0, 20_000, &[b'y'; 30_000], 15_000, EditKind::Single);
    assert!(d.history_bytes() > fixed + 50_000);
    let bytes = d.history_bytes();
    assert_eq!(d.undo(0), Some(15_000));
    assert_eq!(d.history_bytes(), bytes);
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, bytes - 1), 1);
    assert_eq!(d.redo(0), None);
    assert_eq!(contents(&d), vec![b'x'; 20_000]);
    assert!(!d.dirty());
}

#[test]
fn trimming_the_last_group_keeps_the_current_snapshot_and_starts_a_new_group() {
    let mut d = doc(b"");
    append(&mut d, b"abc", EditKind::Typing);
    d.unsaved();
    let before = d.snapshot().clone();
    let revision = d.revision();
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, 0), 1);
    assert!(d.dirty());
    assert!(d.snapshot().same_as(&before));
    assert_eq!(d.revision(), revision);
    assert_eq!(d.history_bytes(), 0);
    assert!(!d.has_history());
    append(&mut d, b"d", EditKind::Typing);
    d.saved(revision); // a background save finished after the new edit
    assert!(d.dirty());
    assert_eq!(d.undo(4), Some(3));
    assert!(!d.dirty());
    assert_eq!(contents(&d), b"abc");
    assert_eq!(d.undo(3), None);
}

#[test]
fn completing_the_current_revision_still_breaks_typing_and_deletions() {
    let mut d = doc(b"");
    append(&mut d, b"ab", EditKind::Typing);
    d.saved(d.revision());
    append(&mut d, b"cd", EditKind::Typing);
    assert_eq!(d.undo(4), Some(2));
    assert!(!d.dirty());
    assert_eq!(contents(&d), b"ab");
    assert_eq!(d.redo(2), Some(4));
    assert!(d.dirty());
    assert_eq!(contents(&d), b"abcd");

    // Backspace at the end, then Delete at a fixed position.
    for (start, before, between, saved) in [(3, 4, 3, b"abc"), (2, 2, 2, b"abd")] {
        let mut d = doc(b"abcd");
        d.edit(start, start + 1, b"", before, EditKind::Deleting);
        d.saved(d.revision());
        d.edit(2, 3, b"", between, EditKind::Deleting);
        assert!(d.dirty());
        assert_eq!(contents(&d), b"ab");
        assert_eq!(d.undo(2), Some(between));
        assert!(!d.dirty());
        assert_eq!(contents(&d), saved);
        assert_eq!(d.undo(between), Some(before));
        assert!(d.dirty());
        assert_eq!(contents(&d), b"abcd");
        assert_eq!(d.redo(before), Some(between));
        assert!(!d.dirty());
        assert_eq!(contents(&d), saved);
        assert_eq!(d.redo(between), Some(2));
        assert!(d.dirty());
        assert_eq!(contents(&d), b"ab");
    }
}

#[test]
fn save_completion_does_not_split_newer_typing_or_deletions() {
    for kind in [EditKind::Typing, EditKind::Deleting] {
        let mut d = doc(b"abcd");
        let change = |d: &mut Document| match kind {
            EditKind::Typing => append(d, "文".as_bytes(), kind),
            EditKind::Deleting => {
                let n = d.snapshot().len();
                d.edit(n - 1, n, b"", n, kind);
            }
            _ => unreachable!(),
        };
        change(&mut d);
        let written = d.snapshot().clone();
        let id = d.revision();
        d.break_group(); // the write was dispatched
        change(&mut d);
        d.saved(id);
        assert!(d.dirty());
        change(&mut d);
        assert!(d.saved_snapshot().unwrap().same_as(&written));
        let edited = contents(&d);
        assert_eq!(d.undo(edited.len() as u64), Some(written.len()));
        assert!(!d.dirty() && d.snapshot().same_as(&written));
        assert_eq!(d.redo(written.len()), Some(edited.len() as u64));
        assert!(d.dirty());
        assert_eq!(contents(&d), edited);
        assert_eq!(d.undo(edited.len() as u64), Some(written.len()));
        assert_eq!(d.undo(written.len()), Some(4));
        assert_eq!(contents(&d), b"abcd");
    }
}

#[test]
fn one_budget_covers_a_hundred_documents_and_redo_only_tabs() {
    let mut tabs: Vec<_> = (0..100).map(|_| doc(b"")).collect();
    for (i, tab) in tabs.iter_mut().enumerate() {
        append(tab, &[i as u8], EditKind::Single);
        if i % 2 == 1 {
            assert_eq!(tab.undo(1), Some(0));
        }
    }
    let budget = 3 * tabs[0].history_bytes();
    assert_eq!(trim(&mut tabs, 1, budget), 97);
    assert_eq!(tabs.iter().map(Document::history_bytes).sum::<u64>(), budget);
    for (i, tab) in tabs.iter().enumerate() {
        assert_eq!(tab.has_history(), i == 1 || i >= 98);
        assert_eq!(tab.dirty(), i % 2 == 0);
        assert_eq!(contents(tab), if i % 2 == 0 { vec![i as u8] } else { vec![] });
    }
    assert_eq!(trim(&mut tabs, 1, 0), 3);
    assert_eq!(trim(&mut tabs, 1, 0), 0);
}

#[test]
fn deleting_a_two_gib_file_range_costs_only_metadata_and_can_be_undone() {
    use std::path::Path;
    use std::sync::Arc;

    assert_eq!(HISTORY_BYTES, 512 << 20);
    // Model a file shortened after opening. Replacing the entire unindexed
    // source needs only its recorded length, never a two-gigabyte allocation.
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/history_budget.rs");
    let len = 2 << 30;
    let source = Source::from_file(&path, std::fs::File::open(&path).unwrap(), len, Arc::new(|| {}));
    let mut d = Document::new(Snapshot::from_source(source, Enc::Utf8));
    d.edit(0, len, b"new", 0, EditKind::Single);
    assert_eq!(contents(&d), b"new");
    assert!(d.dirty());
    assert!((1..4096).contains(&d.history_bytes()));
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, 4096), 0);
    assert_eq!(d.undo(3), Some(0));
    assert!(!d.dirty());
    assert_eq!(d.snapshot().len(), len);
    assert_eq!(d.redo(0), Some(3));
    assert_eq!(contents(&d), b"new");
}

#[test]
fn a_tiny_remaining_slice_can_keep_a_large_paste_alive() {
    let mut d = doc(b"");
    append(&mut d, &[b'x'; 64 * 1024], EditKind::Single);
    d.edit(1, 64 * 1024, b"", 1, EditKind::Single);
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, 0), 2);
    assert_eq!(contents(&d), b"x");
    d.edit(0, 1, b"", 1, EditKind::Single);
    assert!(d.history_bytes() >= 64 * 1024);
    assert_eq!(d.undo(0), Some(1));
    assert_eq!(contents(&d), b"x");
}

#[test]
fn splitting_a_paste_does_not_multiply_its_cost_when_removed_together() {
    let mut d = doc(b"");
    append(&mut d, &[b'x'; 64 * 1024], EditKind::Single);
    for i in 1..8 {
        let at = i * 8192;
        d.edit(at, at, b"!", at, EditKind::Single);
    }
    assert_eq!(trim(std::slice::from_mut(&mut d), 0, 0), 8);
    let len = d.snapshot().len();
    d.edit(0, len, b"", 0, EditKind::Single);
    assert!((64 * 1024..80 * 1024).contains(&d.history_bytes()));
    assert_eq!(d.undo(0), Some(0));
    assert_eq!(d.snapshot().len(), len);
}

#[test]
fn repeated_trimming_keeps_the_active_group_and_a_contiguous_history() {
    let mut d = doc(b"");
    let mut removed = 0;
    let budget = 16 * 1024;
    for _ in 0..2048 {
        d.break_group();
        for byte in [b"a", b"b"] {
            append(&mut d, byte, EditKind::Typing);
            removed += trim(std::slice::from_mut(&mut d), 0, budget);
            assert!(d.history_bytes() <= budget);
        }
    }
    assert!((1..2048).contains(&removed));
    let held = d.history_bytes();
    for i in (removed..2048).rev() {
        let at = 2 * i as u64;
        assert_eq!(d.undo(at + 2), Some(at));
        assert_eq!(d.snapshot().len(), at);
    }
    assert_eq!(d.undo(0), None);
    for i in removed..2048 {
        let at = 2 * i as u64;
        assert_eq!(d.redo(at), Some(at + 2));
        assert_eq!(d.snapshot().len(), at + 2);
    }
    assert_eq!(d.redo(0), None);
    assert_eq!(d.history_bytes(), held);
    assert_eq!(contents(&d), b"ab".repeat(2048));
}
