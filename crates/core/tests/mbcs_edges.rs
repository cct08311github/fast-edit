use fastedit_core::{backup, batch::Change, rows::CUT, Access::Block, Document, EditKind, Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;

const PAIRS: [(Enc, u8); 4] = [(Enc::Big5, 0xa4), (Enc::Gb18030, 0xa4), (Enc::ShiftJis, 0x81), (Enc::EucKr, 0xa1)];

fn check_rows(s: &Snapshot) {
    for i in [1, 2, 3, 7, 8, 9, 15, 31, 127, 128, 129, 252, 511, 512, 1023, 1024, 2047, 2048, 2049] {
        let at = i * CUT;
        let row = at + 1;
        let prev = if i == 1 { 0 } else { row - CUT };
        assert_eq!(s.row_start(at, Block), Some(prev), "{:?} at {at}", s.enc);
        assert_eq!(s.row_start(row, Block), Some(row));
        assert_eq!(s.row_start(row + 1, Block), Some(row));
        assert_eq!(s.next_row(prev, Block), Some(Some(row)));
        assert_eq!(s.prev_row(row, Block), Some(Some(prev)));
    }
}

#[test]
fn ambiguous_trails_across_lines_pages_and_delta_chunks_have_one_alignment() {
    for (enc, byte) in PAIRS {
        let mut bytes = vec![byte; (2051 * CUT) as usize + 1];
        bytes[0] = b'x';
        assert_eq!(enc.char_len(&bytes[1..]), (2, true));
        let cancel = AtomicBool::new(false);
        let original = Snapshot::from_source(Source::from_bytes(bytes.clone(), enc), enc);
        check_rows(&original);
        assert_eq!(original.can_splice(2048 * CUT, 2048 * CUT, b"x", Block), Some(false));
        assert_eq!(original.can_splice(2048 * CUT + 1, 2048 * CUT + 1, b"x", Block), Some(true));
        let insert = |at| Change { start: at, end: at, text: " " };
        let at = 2048 * CUT;
        assert!(original.prepare(&[insert(at)], &cancel).is_err());
        assert!(original.prepare(&[insert(at + 1)], &cancel).is_ok());
        let base = Source::from_bytes(vec![], enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        doc.edit(0, 0, &bytes, 0, EditKind::Single);
        check_rows(doc.snapshot());
        let mut out = Vec::new();
        backup::write(&mut out, doc.snapshot(), Some(&base)).unwrap();
        let (s, _) = backup::read(out.as_slice(), out.len() as u64, Some(base)).unwrap();
        assert_eq!(s.read(0, s.len(), Block).unwrap(), bytes);
        check_rows(&s);
    }
}

#[test]
fn ordinary_edits_do_not_join_neighbors_into_a_new_character() {
    for (enc, bytes, start, end, insert) in [
        (Enc::Big5, &b"\xa4 x"[..], 1, 2, &b"@"[..]),
        (Enc::Big5, b"\xa4 @", 1, 2, b""),
        (Enc::ShiftJis, b"\x81 @", 1, 2, b""),
        (Enc::EucKr, b"\xa1 \xa1", 1, 2, b""),
        (Enc::Gb18030, b"\x810 \x810", 2, 3, b""),
        (Enc::Utf8, b"\xc2 \xa2", 1, 2, b""),
        (Enc::Utf8, b"\r\n", 1, 1, b"x"),
        (Enc::Utf8, b"\rX\n", 1, 2, b""),
        (Enc::Utf8, b"\xef\xbb\xbfY", 0, 3, b""),
        (Enc::Utf16Le, b"\x00\xd8x\0\x00\xdc", 2, 4, b""),
        (Enc::Utf16Be, b"\xd8\x00\0x\xdc\x00", 2, 4, b""),
        (Enc::Utf16Le, b"\x00\xd8\x00\xdc", 2, 2, b"X\0"),
    ] {
        let s = Snapshot::from_source(Source::from_bytes(bytes.to_vec(), enc), enc);
        assert_eq!(s.can_splice(start, end, insert, Block), Some(false), "{enc:?} {bytes:?}");
        let at = s.len();
        assert_eq!(s.can_splice(at, at, &enc.encode(" ").unwrap(), Block), Some(true));
    }
}

#[test]
fn four_byte_and_crlf_cuts_agree_in_both_directions() {
    for shift in 1..=3 {
        let mut bytes = vec![b'x'; shift];
        bytes.extend([0x81, 0x30, 0x81, 0x30].repeat(16384));
        let s = Snapshot::from_source(Source::from_bytes(bytes, Enc::Gb18030), Enc::Gb18030);
        for i in 1..=31 {
            let at = i * CUT;
            let next = at + shift as u64;
            let prev = if i == 1 { 0 } else { next - CUT };
            assert_eq!(s.next_row(prev, Block), Some(Some(next)));
            assert_eq!(s.prev_row(next, Block), Some(Some(prev)));
            assert_eq!(s.row_start(next, Block), Some(next));
        }
    }
    for enc in Enc::ALL.into_iter().chain(Enc::EXTRA) {
        let n = CUT as usize / enc.unit() - 1;
        let mut bytes = enc.encode(&"a".repeat(n)).unwrap();
        bytes.extend_from_slice(&enc.encode("\r\nb").unwrap());
        let s = Snapshot::from_source(Source::from_bytes(bytes, enc), enc);
        let next = CUT + enc.unit() as u64;
        assert_eq!(s.next_row(0, Block), Some(Some(next)));
        assert_eq!(s.row_start(next, Block), Some(next));
        assert_eq!(s.prev_row(next, Block), Some(Some(0)));
    }
}
