use fastedit_core::{batch::Change, convert::Eol, tree::Format, Access, Document, EditKind, Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;

fn document(enc: Enc, data: &[u8]) -> Document {
    Document::new(Snapshot::from_source(Source::from_bytes(data.to_vec(), enc), enc))
}

fn bytes(doc: &Document) -> Vec<u8> {
    let s = doc.snapshot();
    let mut v = vec![];
    s.read_into(0, s.len(), &mut v).unwrap();
    v
}

fn change(start: u64, end: u64, text: &str) -> Change<'_> {
    Change { start, end, text }
}

#[test]
fn a_conversion_after_replacing_every_byte_restores_exact_bases_and_carets() {
    let from = Format { start: 0, eol: Eol::Cr };
    let to = Format { start: 2, eol: Eol::CrLf };
    let mut doc = document(Enc::Utf8, b"x\ry\r");
    let first = doc.snapshot().base().unwrap().clone();
    doc.edit_many(&[change(0, 4, "甲\r乙\r"), change(4, 4, "三")], 2).unwrap();
    let old = doc.snapshot().clone();
    assert!(old.cr_only());
    assert_eq!(old.newlines(), Some(2));
    for n in 0..=2 {
        assert_eq!(old.line_start(n, Access::Block), Some(n * 4));
        assert_eq!(old.row_start(n * 4 + 3, Access::Block), Some(n * 4));
    }
    let raw = Enc::Utf16Be.encode("\u{feff}甲\r\n乙\r\n三").unwrap();
    let output = document(Enc::Utf16Be, &raw).snapshot().clone();
    let second = output.base().unwrap().clone();
    doc.converted(&old, output, from, to, 8).unwrap();
    assert!(doc.history_bytes() > 0);
    assert_eq!(bytes(&doc), raw);
    assert_eq!(doc.snapshot().format(), Some(to));
    doc.saved(doc.revision());
    doc.edit(2, 2, &[0, b'a'], 2, EditKind::Single);
    assert_eq!(doc.undo(4), Some(2));
    assert!(!doc.dirty());
    assert_eq!(doc.undo(14), Some(8));
    assert_eq!(doc.snapshot().enc, Enc::Utf8);
    assert!(std::sync::Arc::ptr_eq(&first, doc.snapshot().base().unwrap()));
    assert_eq!(doc.snapshot().format(), Some(from));
    assert_eq!(bytes(&doc), "甲\r乙\r三".as_bytes());
    assert!(doc.dirty());
    assert_eq!(doc.undo(8), Some(2));
    assert_eq!(bytes(&doc), b"x\ry\r");
    assert_eq!(doc.redo(2), Some(8));
    assert_eq!(doc.redo(8), Some(14));
    assert_eq!(doc.snapshot().format(), Some(to));
    assert!(std::sync::Arc::ptr_eq(&second, doc.snapshot().base().unwrap()));
    assert_eq!(doc.snapshot().enc, Enc::Utf16Be);
    assert_eq!(bytes(&doc), raw);
    assert!(!doc.dirty());
    assert_eq!(doc.redo(2), Some(4));
}

#[test]
fn conversions_validate_both_revisions_before_touching_undo_or_redo() {
    let cr = Format { start: 0, eol: Eol::Cr };
    let lf = Format { start: 0, eol: Eol::Lf };
    let mut d = document(Enc::Utf8, b"a\n");
    let original = d.snapshot().clone();
    let result = document(Enc::Utf8, b"a\r").snapshot().clone();
    d.edit(0, 0, b"X", 0, EditKind::Single);
    assert!(d.converted(&original, result.clone(), lf, cr, 0).is_err());
    let edited = d.snapshot().clone();
    assert_eq!(d.undo(1), Some(0));
    assert!(d.converted(&original, edited, lf, lf, 0).is_err());
    assert!(d.converted(&original, result.clone(), lf, lf, 0).is_err());
    assert!(d.converted(&original, result, Format { start: 1, ..lf }, cr, 0).is_err());
    let mut no_bom = document(Enc::Utf8, b"abc");
    let initial = no_bom.snapshot().clone();
    assert!(no_bom.converted(&initial, original, Format { start: 3, ..lf }, lf, 3).is_err());
    assert!(!no_bom.dirty());
    assert!(!d.dirty());
    assert_eq!(d.redo(0), Some(1));
    assert_eq!(bytes(&d), b"Xa\n");
}

#[test]
fn long_display_rows_never_leave_an_editable_gap_inside_crlf() {
    use fastedit_core::rows::CUT;
    for enc in Enc::ALL {
        let unit = enc.unit() as u64;
        let text = "x".repeat((CUT / unit - 1) as usize) + "\r\nz";
        let d = document(enc, &enc.encode(&text).unwrap());
        let s = d.snapshot();
        assert_eq!(s.next_row(0, Access::Block), Some(Some(CUT + unit)));
        assert_eq!(s.row_start(CUT, Access::Block), Some(0));
        assert_eq!(s.prev_row(CUT + unit, Access::Block), Some(Some(0)));
        assert!(s.prepare(&[change(CUT, CUT, "!")], &AtomicBool::new(false)).is_err());
    }
}

#[test]
fn blank_documents_do_not_accept_stale_batches_from_other_bases() {
    let mut d = document(Enc::Utf8, b"");
    let old = d.snapshot().clone();
    let edits = old.prepare(&[change(0, 0, "x")], &AtomicBool::new(false)).unwrap();
    let result = document(Enc::Utf8, b"").snapshot().clone();
    let lf = Format { start: 0, eol: Eol::Lf };
    let cr = Format { start: 0, eol: Eol::Cr };
    d.converted(&old, result, lf, cr, 0).unwrap();
    assert!(d.apply(edits, 0).is_err());
    assert!(d.snapshot().cr_only());
    d.edit(0, 0, b"z\r", 0, EditKind::Single);
    assert_eq!(d.snapshot().newlines(), Some(1));
    assert_eq!(d.undo(2), Some(0));
    assert_eq!(d.undo(0), Some(0));
    assert!(!d.snapshot().cr_only());
}

#[test]
fn all_offsets_use_the_input_and_undo_redo_are_single_steps() {
    for enc in Enc::ALL.into_iter().chain([Enc::ShiftJis, Enc::EucKr, Enc::Windows1252]) {
        let (old, new) = match enc {
            Enc::ShiftJis => ("日本", "あ"),
            Enc::EucKr => ("한글", "가"),
            Enc::Windows1252 => ("éñ", "ç"),
            _ => ("中文", "漢"),
        };
        let raw = enc.encode(&format!("ab{old}\r\ncd")).unwrap();
        let mut doc = document(enc, &raw);
        let offset = |s| enc.encode(s).unwrap().len() as u64;
        let start = offset("ab");
        let end = start + offset(old);
        let tail = end + offset("\r\n");
        let edits = [
            change(0, start, "first"),
            change(start, end, new),
            change(tail, tail, "1"),
            change(tail, tail, "2"),
            change(tail, tail + offset("c"), ""),
        ];
        assert!(doc.edit_many(&edits, end).unwrap());
        let expected = enc.encode(&format!("first{new}\r\n12d")).unwrap();
        assert_eq!(bytes(&doc), expected);
        assert!(doc.dirty());
        assert_eq!(doc.undo(0), Some(end));
        assert_eq!(doc.undo(0), None);
        assert!(!doc.dirty());
        assert_eq!(bytes(&doc), raw);
        assert_eq!(doc.redo(end), Some(0));
        assert_eq!(doc.redo(0), None);
        assert_eq!(bytes(&doc), expected);
    }
}

#[test]
fn rejected_batches_and_noops_leave_the_redo_branch_and_saved_version_alone() {
    let mut d = document(Enc::Big5, b"abc\r\ndef");
    d.edit(0, 0, b"ok", 0, EditKind::Single);
    d.undo(2).unwrap();
    let original = d.snapshot().clone();
    let cost = d.history_bytes();
    for bad in [
        vec![change(0, 1, ""), change(2, 3, "😀")],
        vec![change(1, 4, "x")],
        vec![change(0, 2, "x"), change(1, 2, "y")],
        vec![change(2, 2, ""), change(0, 0, "")],
        vec![change(3, 1, "")],
        vec![change(0, u64::MAX, "")],
    ] {
        assert!(d.edit_many(&bad, 0).is_err());
    }
    assert!(d.snapshot().prepare(&[change(0, 2, "")], &AtomicBool::new(true)).is_err());
    assert!(!d.edit_many(&[], 0).unwrap());
    assert!(!d.edit_many(&[change(0, 2, "ab"), change(8, 8, "")], 0).unwrap());
    assert!(original.same_as(d.snapshot()));
    assert_eq!(d.revision(), 0);
    assert_eq!(d.history_bytes(), cost);
    d.redo(0).unwrap();
    assert_eq!(bytes(&d), b"okabc\r\ndef");
}

#[test]
fn stale_results_cannot_replace_new_typing_or_merge_two_typing_groups() {
    let mut d = document(Enc::Utf8, b"abc");
    let old = d.snapshot().prepare(&[change(0, 1, "z")], &AtomicBool::new(false)).unwrap();
    d.edit(3, 3, b"d", 3, EditKind::Typing);
    assert!(d.apply(old, 1).is_err());
    assert_eq!(bytes(&d), b"abcd");
    assert!(d.edit_many(&[change(1, 2, "x")], 4).unwrap());
    d.edit(4, 4, b"e", 4, EditKind::Typing);
    for expected in ["axcd", "abcd", "abc"] {
        d.undo(5).unwrap();
        assert_eq!(bytes(&d), expected.as_bytes());
    }
}

#[test]
fn no_splitting_boms_surrogates_crlf_or_trail_bytes_even_across_blocks() {
    for enc in Enc::ALL.into_iter().chain([Enc::ShiftJis, Enc::EucKr]) {
        let u = enc.unit();
        let prefix = 64 * 1024 - u;
        let mut raw = enc.encode(&"x".repeat(prefix / u)).unwrap();
        let symbol = match enc {
            Enc::Big5 => "許",
            Enc::ShiftJis => "あ",
            Enc::EucKr => "가",
            _ => "😀",
        };
        let wide = enc.encode(symbol).unwrap();
        assert!(wide.len() > u);
        raw.extend(&wide);
        raw.extend(enc.encode("\r\ntail").unwrap());
        let mut d = document(enc, &raw);
        for mid in (prefix + 1)..(prefix + wide.len()) {
            let at = mid as u64;
            assert!(d.edit_many(&[change(at, at, "no")], 0).is_err(), "{enc:?} {at}");
        }
        let crlf = (prefix + wide.len() + u) as u64;
        assert!(d.edit_many(&[change(crlf, crlf, "")], 0).is_err());
        assert_eq!(bytes(&d), raw);
        assert!(d.edit_many(&[change(prefix as u64, crlf - u as u64, "a")], 0).unwrap());
        if !enc.is_legacy() {
            let mut bom = document(enc, &enc.encode("\u{feff}x").unwrap());
            assert!(bom.edit_many(&[change(0, 0, "before")], 0).is_err());
        }
    }
}

#[test]
fn replacements_cannot_absorb_bad_leads_or_form_split_newlines() {
    for enc in [Enc::Big5, Enc::Gb18030] {
        for n in [0, 65535, 65536] {
            let mut data = vec![b'a'; n];
            data.extend([0xa4, b' ', b'Z']);
            let mut d = document(enc, &data);
            let at = n as u64 + 1;
            for replacement in ["@", ""] {
                assert!(d.edit_many(&[change(at, at + 1, replacement)], 0).is_err());
                assert_eq!(bytes(&d), data);
                assert!(!d.dirty());
            }
        }
    }
    for enc in Enc::ALL {
        let mut d = document(enc, &enc.encode("a\rb").unwrap());
        let p = 2 * enc.unit() as u64;
        assert!(d.edit_many(&[change(p, p, "\n")], p).is_err());
        assert!(!d.dirty());
        let mut d = document(enc, &enc.encode("a\r_x\n").unwrap());
        let end = 4 * enc.unit() as u64;
        assert!(d.edit_many(&[change(p, end, "")], p).is_err());
        assert!(!d.dirty());
    }
}

#[test]
fn ambiguous_big5_boundaries_are_walked_from_a_known_start() {
    let mut raw = vec![b'x'];
    raw.extend(vec![0xa4; 200_000]);
    let mut d = document(Enc::Big5, &raw);
    assert!(d.edit_many(&[change(131_072, 131_072, "x")], 0).is_err());
    assert!(d.edit_many(&[change(131_073, 131_073, "x")], 0).unwrap());
    assert_eq!(d.undo(1), Some(0));
    assert_eq!(bytes(&d), raw);
}

#[test]
fn invalid_bytes_outside_ranges_remain_identical() {
    let mut d = document(Enc::Utf8, b"\xffa\xef\xbf\xbdb\x80");
    assert!(d.edit_many(&[change(1, 2, "AB"), change(5, 6, "C")], 0).unwrap());
    assert_eq!(bytes(&d), b"\xffAB\xef\xbf\xbdC\x80");
    d.undo(1).unwrap();
    assert_eq!(bytes(&d), b"\xffa\xef\xbf\xbdb\x80");
}

#[test]
fn a_batch_can_remove_or_replace_an_incomplete_utf16_tail_but_cannot_append_to_it() {
    for enc in [Enc::Utf16Le, Enc::Utf16Be] {
        for units in [1, 32_768, 32_769] {
            let mut raw = enc.encode(&"a".repeat(units)).unwrap();
            raw.push(0xd8);
            let mut doc = document(enc, &raw);
            let end = raw.len() as u64;
            for (start, text) in [(0, "all"), (end - 1, ""), (end - 1, "尾")] {
                let insert = enc.encode(text).unwrap();
                assert_eq!(doc.snapshot().can_splice(start, end, &insert, Access::Block), Some(true));
                assert!(doc.edit_many(&[change(start, end, text)], start).unwrap());
                assert_eq!(bytes(&doc), [&raw[..start as usize], &insert].concat());
                assert_eq!(doc.undo(0), Some(start));
                assert_eq!(bytes(&doc), raw);
            }
            let state = (doc.revision(), doc.history_bytes());
            for at in [1, end] {
                assert_eq!(doc.snapshot().can_splice(at, at, &enc.encode("!").unwrap(), Access::Block), Some(false));
                assert!(doc.edit_many(&[change(at, at, "!")], at).is_err());
            }
            assert!(doc.edit_many(&[change(0, 1, "!")], 0).is_err());
            assert_eq!((doc.revision(), doc.history_bytes()), state);
            assert_eq!(bytes(&doc), raw);
            assert!(doc.redo(0).is_some());
        }
    }
}
