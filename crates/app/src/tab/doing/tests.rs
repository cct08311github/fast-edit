use crate::edit::Cmd;
use crate::file_actions::Change;
use crate::tab::{Act, After, Check, Doing, Tab, UnderWay};
use fastedit_core::{Document, Enc, Snapshot, Source};

const Y: bool = true;
const N: bool = false;

type Reason = (UnderWay, fn(&mut Tab));

/// In the order of the columns below.
const REASONS: [Reason; 8] = [
    (UnderWay::WRITING, |t| t.buf.pretend_writing(None)),
    (UnderWay::CONVERTING, |t| {
        t.buf.pretend_converting();
    }),
    (UnderWay::COMPARING, |t| t.buf.pretend_comparing()),
    (UnderWay::CHECKING, |t| t.buf.pretend_checking_original()),
    (UnderWay::OPENING, |t| t.buf.pretend_opening("a.txt".into(), false)),
    (UnderWay::RESTORING, |t| t.buf.begin_restoring()),
    (UnderWay::TYPING, |t| t.view.queue.push_back(Cmd::Delete)),
    (UnderWay::LEAVING, |t| t.buf.after = Some(After::Close)),
];

#[test]
fn what_each_act_can_start_beside() {
    //                             writing converting comparing checking opening restoring typing leaving
    let table: [(Act, [bool; 8]); 13] = [
        (Act::Save,             [N, Y, Y, Y, Y, Y, N, Y]),
        (Act::Replace,          [N, Y, Y, Y, Y, Y, Y, Y]),
        (Act::SaveInBatch,      [N, N, Y, Y, N, Y, N, N]),
        (Act::EditorLock,       [N, N, Y, Y, N, Y, N, Y]),
        (Act::FileAction,       [N, N, N, N, N, N, N, N]),
        (Act::Convert,          [N, N, N, Y, N, N, N, N]),
        (Act::ApplyConversion,  [N, Y, N, Y, N, N, N, N]),
        (Act::Reload,           [N, Y, Y, Y, Y, Y, N, Y]),
        (Act::Move,             [N, N, N, Y, N, N, Y, N]),
        (Act::Separate,         [N, N, N, Y, N, N, N, N]),
        (Act::Record,           [N, N, N, Y, N, N, N, Y]),
        (Act::Park,             [N, N, N, Y, N, Y, N, N]),
        (Act::Discard,          [N, N, Y, Y, Y, Y, N, N]),
    ];
    for (act, allowed) in table {
        assert!(Tab::new().can_start(act), "{act:?} on an idle tab");
        for ((reason, make), allowed) in REASONS.iter().zip(allowed) {
            let mut t = Tab::new();
            make(&mut t);
            assert_eq!(t.under_way(), *reason);
            assert_eq!(t.can_start(act), allowed, "{act:?} beside {reason:?}");
        }
    }
}

#[test]
fn only_writing_and_typing_keep_a_tab_open() {
    let kept = [Y, N, N, N, N, N, Y, N];
    for ((reason, make), kept) in REASONS.iter().zip(kept) {
        let mut t = Tab::new();
        make(&mut t);
        assert_eq!(t.keeps_open(), if kept { *reason } else { UnderWay::NONE }, "{reason:?}");
    }
}

#[test]
fn a_reply_to_an_earlier_operation_leaves_the_state_alone() {
    let mut t = Tab::new();
    let old = t.buf.pretend_saving("a.txt".into(), false);
    let new = t.buf.pretend_saving("b.txt".into(), false);
    assert!(t.buf.settle(old).is_none());
    assert_eq!(t.buf.saving_to().and_then(|p| p.to_str()), Some("b.txt"));
    assert!(matches!(t.buf.settle(new), Some(Doing::Saving(_))));
    assert!(!t.buf.writing());

    t.buf.pretend_checking_original();
    let Check::Original(old) = t.buf.check else { panic!("no check") };
    t.buf.pretend_checking_original();
    assert!(!t.buf.settle_check(old));
    assert!(t.buf.checking_original());
}

fn new_bytes(t: &mut Tab) {
    let source = Source::from_bytes(b"new".to_vec(), Enc::Utf8);
    t.replace_bytes(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
}

#[test]
fn new_bytes_end_what_was_meant_for_the_old_ones() {
    type Case = (&'static str, fn(&mut Tab), bool);
    // The last column: whether it is still under way afterwards.
    let table: [Case; 7] = [
        ("converting", |t| {
            t.buf.pretend_converting();
        }, false),
        ("copy first", |t| t.buf.pretend_copy_first("a.txt".into(), false), false),
        ("compare first", |t| t.buf.pretend_compare_first(None), false),
        ("checking the target", |t| {
            t.buf.pretend_checking("a.txt".into());
        }, true),
        ("saving", |t| {
            t.buf.pretend_saving("a.txt".into(), false);
        }, true),
        ("file action", |t| {
            t.buf.begin_file_action(Change::ReadOnly(true), Default::default());
        }, false),
        ("checking the original", |t| t.buf.pretend_checking_original(), false),
    ];
    for (name, make, kept) in table {
        let mut t = Tab::new();
        make(&mut t);
        assert!(!t.under_way().is_empty(), "{name}");
        new_bytes(&mut t);
        assert_eq!(!t.under_way().is_empty(), kept, "{name}");
    }
}

#[test]
fn a_save_still_reports_after_the_bytes_are_replaced() {
    let mut t = Tab::new();
    let publishing = Some((t.buf.doc.revision(), false));
    let op = t.buf.begin_saving("a.txt".into(), false, publishing, Default::default());
    assert!(t.buf.publishing().is_some());
    new_bytes(&mut t);
    assert!(t.buf.writing() && t.buf.publishing().is_none());
    assert!(t.buf.settle_saving(op).is_some());
}
