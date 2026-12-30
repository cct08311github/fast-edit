mod support;
use fastedit_core::backup::{self, Checksum};
use fastedit_core::source::PAGE;
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source, SMALL_FILE};
use std::io::{self, Read, Write};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

fn checksum(data: &[u8]) -> u32 {
    let mut c = Checksum::default();
    c.update(data);
    c.finish()
}

#[test]
fn crc_is_independent_of_chunk_boundaries() {
    assert_eq!(checksum(&[]), 0);
    assert_eq!(checksum(b"123456789"), 0xcbf4_3926);
    for split in 0..=9 {
        let (head, tail) = b"123456789".split_at(split);
        let mut crc = Checksum::default();
        crc.update(head);
        crc.update(tail);
        assert_eq!(crc.finish(), 0xcbf4_3926);
    }
    let data: Vec<_> = (0..=255).collect();
    for n in 1..=data.len() {
        let mut c = Checksum::default();
        for chunk in data.chunks(n) {
            c.update(chunk);
            c.update(&[]);
        }
        assert_eq!(c.finish(), 0x2905_8c73);
    }
}

fn encode(s: &Snapshot, base: Option<&Source>) -> Vec<u8> {
    let mut out = Vec::new();
    backup::write(&mut out, s, base).unwrap();
    out
}

fn decode(data: &[u8], base: Option<&Arc<Source>>) -> io::Result<(Snapshot, Arc<Source>)> {
    backup::read(data, data.len() as u64, base.cloned())
}

fn round_trip(s: &Snapshot, base: Option<&Arc<Source>>) {
    let payload = encode(s, base.map(Arc::as_ref));
    let base_len = base.map(|src| src.len());
    assert_eq!(backup::verify(&payload[..], payload.len() as u64, base_len, s.enc).unwrap(), s.len());
    let (restored, src) = decode(&payload, base).unwrap();
    if let Some(base) = base {
        assert!(Arc::ptr_eq(&src, base));
    } else {
        assert_eq!(src.len(), s.len());
        assert!(src.in_memory());
    }
    let expected = s.read(0, s.len(), Access::Block).unwrap();
    assert_eq!(restored.enc, s.enc);
    assert_eq!(restored.len(), s.len());
    assert_eq!(restored.read(0, s.len(), Access::Block).unwrap(), expected);
    let n = s.enc.count_newlines(&expected);
    assert_eq!(restored.newlines(), Some(n));
    for line in 1..=n + 1 {
        let off = s.enc.after_nth_newline(&expected, line).map(|v| v as u64);
        assert_eq!(restored.line_start(line, Access::Block), off);
        if let Some(off) = off {
            assert_eq!(restored.line_of(off, Access::Block), Some(line));
        }
    }
    assert_eq!(encode(&restored, base.map(Arc::as_ref)), payload);
    let mut doc = Document::new(restored);
    doc.edit(0, s.len(), &s.enc.encode("a").unwrap(), 0, EditKind::Single);
    assert_eq!(doc.undo(0), Some(0));
    assert_eq!(doc.snapshot().read(0, s.len(), Access::Block).unwrap(), expected);
}

#[test]
fn recovery_preserves_a_leading_text_feff_and_cr_preference_without_a_break() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let src = Source::from_bytes(enc.encode("x\u{feff}z\r").unwrap(), enc);
        let mut d = Document::new(Snapshot::from_source(src.clone(), enc));
        let u = enc.unit() as u64;
        d.edit(0, u, b"", 0, EditKind::Single);
        let n = d.snapshot().len();
        d.edit(n - u, n, b"", n, EditKind::Single);
        for base in [None, Some(&src)] {
            let payload = encode(d.snapshot(), base.map(Arc::as_ref));
            let (s, copy) = decode(&payload, base).unwrap();
            assert!(s.cr_only());
            assert_eq!(s.signature(), Some(0));
            assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), enc.encode("\u{feff}z").unwrap());
            let mut d = Document::new(s);
            d.edit(0, 0, &enc.encode("\r").unwrap(), 0, EditKind::Single);
            let delta = encode(d.snapshot(), Some(&copy));
            let (s, _) = decode(&delta, Some(&copy)).unwrap();
            assert!(s.cr_only());
            assert_eq!(s.newlines(), Some(1));
            assert_eq!(s.line_start(1, Access::Block), Some(u));
        }
    }
}

#[test]
fn edits_keep_bytes_index_and_undo_for_all_encodings() {
    for enc in Enc::ALL.into_iter().chain(Enc::EXTRA) {
        let head = match enc {
            Enc::ShiftJis => "日本",
            Enc::EucKr => "한글",
            Enc::Windows1252 => "éñ",
            _ if Enc::ALL.contains(&enc) => "中文",
            _ => "ab",
        };
        let mut bytes = enc.encode(&format!("{head}\r\na\nbc\n")).unwrap();
        bytes.push(0xff); // Preserve even an incomplete final unit.
        let base = Source::from_bytes(bytes, enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        let u = enc.unit() as u64;
        doc.edit(0, 0, &enc.encode("new\ntext").unwrap(), 0, EditKind::Single);
        doc.edit(u, 3 * u, &enc.encode("x\n").unwrap(), u, EditKind::Single);
        let end = doc.snapshot().len() - 1;
        doc.edit(end - 4 * u, end - 2 * u, b"", end, EditKind::Single);
        round_trip(doc.snapshot(), None);
        round_trip(doc.snapshot(), Some(&base));
        doc.edit(0, doc.snapshot().len(), b"", 0, EditKind::Single);
        round_trip(doc.snapshot(), None);
        round_trip(doc.snapshot(), Some(&base));
    }
}

#[test]
fn double_byte_batch_at_a_block_boundary_survives_both_backup_formats() {
    use fastedit_core::batch::Change;
    for (enc, before, after) in [(Enc::ShiftJis, "あ", "い"), (Enc::EucKr, "가", "나")] {
        let head = "x".repeat(65535);
        let raw = enc.encode(&format!("{head}{before}\r\nend")).unwrap();
        let base = Source::from_bytes(raw.clone(), enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        let changes = [Change { start: 65535, end: 65537, text: after }];
        assert!(doc.edit_many(&changes, 65535).unwrap());
        let expected = enc.encode(&format!("{head}{after}\r\nend")).unwrap();
        assert_eq!(doc.snapshot().read(0, expected.len() as u64, Access::Block).unwrap(), expected);
        round_trip(doc.snapshot(), None);
        round_trip(doc.snapshot(), Some(&base));
        assert_eq!(doc.undo(0), Some(65535));
        assert_eq!(doc.snapshot().read(0, raw.len() as u64, Access::Block).unwrap(), raw);
    }
}

#[test]
fn empty_base_and_added_bytes_cross_page_boundaries() {
    let base = Source::from_bytes(vec![], Enc::Utf8);
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
    let mut data = vec![b'x'; PAGE * 3 + 1];
    for i in [0, PAGE - 1, PAGE, 2 * PAGE, 3 * PAGE] {
        data[i] = b'\n';
    }
    doc.edit(0, 0, &data, 0, EditKind::Single);
    doc.edit(2, 5, b"new\n", 0, EditKind::Single);
    round_trip(doc.snapshot(), None);
    round_trip(doc.snapshot(), Some(&base));
}

#[test]
fn a_large_batch_cannot_commit_a_revision_that_exceeds_the_delta_format() {
    use fastedit_core::batch::Change;
    let count = backup::MAX_PARTS / 2 - 1;
    let path = support::TempFile::new("batch-fragments", &b"a-".repeat(count as usize));
    let file = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    let len = SMALL_FILE + 1;
    file.set_len(len).unwrap();
    let base = Source::from_file(&path, file, len, Arc::new(|| {}));
    assert!(base.build_index(Enc::Utf8, 2, &AtomicBool::new(false), &|_| {}));
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
    // Multiple undoable batches, each well below the history limit.
    let changes: Vec<_> = (0..count).map(|i| Change { start: 2 * i + 1, end: 2 * i + 2, text: "x" }).collect();
    for batch in changes.chunks(8192).rev() {
        assert!(doc.edit_many(batch, 0).unwrap());
    }
    assert!(doc.edit_many(&[Change { start: 0, end: 0, text: "!" }], 0).unwrap());
    let before = doc.snapshot().clone();
    let payload = encode(&before, Some(&base));
    let overhead = encode(&Snapshot::from_source(Source::from_bytes(vec![], Enc::Utf8), Enc::Utf8), None).len();
    assert_eq!((payload.len() - overhead) as u64, backup::MAX_PARTS * 16 + count + 1);
    assert_eq!(backup::verify(&payload[..], payload.len() as u64, Some(len), Enc::Utf8).unwrap(), len + 1);
    let at = 2 * count + 3;
    let extra = Change { start: at, end: at + 1, text: "y" };
    let shrink = Change { start: at + 1, end: at + 3, text: "" };
    // This result is exactly SMALL_FILE. Its complete backup needs no ranges.
    assert!(doc.edit_many(&[extra, shrink], at).unwrap());
    assert_eq!(doc.snapshot().len(), SMALL_FILE);
    assert_eq!(doc.undo(at + 1), Some(at));
    let prior = (doc.revision(), doc.history_bytes());
    let error = doc.edit_many(&[extra], at).unwrap_err();
    assert!(error.to_string().contains("備份片段"));
    assert_eq!((doc.revision(), doc.history_bytes()), prior);
    assert!(before.same_as(doc.snapshot()));
    assert_eq!(doc.redo(at), Some(at + 1));
    assert_eq!(doc.snapshot().len(), SMALL_FILE);
    assert_eq!(doc.snapshot().read(at, at + 1, Access::Block).unwrap(), b"y");
}

#[test]
fn large_file_uses_only_ranges_and_edits() {
    let path = support::TempFile::new("backup", &[]);
    let f = std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    let len = SMALL_FILE + 111;
    f.set_len(len).unwrap();
    let unindexed = Source::from_file(&path, f.try_clone().unwrap(), len, Arc::new(|| {}));
    let base = Source::from_file(&path, f, len, Arc::new(|| {}));
    assert!(base.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
    doc.edit(7, 11, b"x\ny", 0, EditKind::Single);
    doc.edit(len - 8, len - 5, b"end\n", 0, EditKind::Single);
    assert!(backup::write(io::sink(), doc.snapshot(), None).is_err());
    base.drop_pages();
    let payload = encode(doc.snapshot(), Some(&base));
    assert!(payload.len() < 256);
    assert_eq!(base.cached_bytes(), 0);
    assert!(decode(&payload, Some(&unindexed)).is_err());
    assert_eq!(backup::verify(&payload[..], payload.len() as u64, Some(len), Enc::Utf8).unwrap(), len);
    assert_eq!(base.cached_bytes(), 0);
    let (s, source) = decode(&payload, Some(&base)).unwrap();
    assert!(Arc::ptr_eq(&base, &source));
    assert!(!s.is_whole_source(&source));
    assert!(Snapshot::from_source(source.clone(), Enc::Utf8).is_whole_source(&source));
    assert!(!source.in_memory());
    assert!(source.cached_bytes() <= 2 * PAGE);
    assert_eq!(s.len(), len);
    assert_eq!(s.newlines(), Some(2));
    assert_eq!(s.line_start(2, Access::Block), Some(len - 4));
    for at in [0, len / 2, len - 16] {
        assert_eq!(s.read(at, at + 16, Access::Block), doc.snapshot().read(at, at + 16, Access::Block));
    }
    // A formerly large document is eligible for a full backup exactly at the limit.
    doc.edit(SMALL_FILE, len, b"", 0, EditKind::Single);
    backup::write(io::sink(), doc.snapshot(), None).unwrap();
}

#[test]
fn damaged_truncated_or_extended_backups_never_return_partial_content() {
    let base = Source::from_bytes(b"one\ntwo".to_vec(), Enc::Utf8);
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
    doc.edit(2, 5, b"draft", 0, EditKind::Single);
    for original in [None, Some(&base)] {
        let payload = encode(doc.snapshot(), original.map(Arc::as_ref));
        let len = payload.len() as u64;
        let base_len = original.map(|src| src.len());
        for i in 0..payload.len() {
            let mut bad = payload.clone();
            bad[i] ^= 1;
            assert!(decode(&bad, original).is_err());
            assert!(backup::verify(&bad[..], len, base_len, Enc::Utf8).is_err());
            assert!(backup::verify(&payload[..i], len, base_len, Enc::Utf8).is_err());
            assert!(decode(&payload[..i], original).is_err());
            assert!(backup::read(&payload[..i], len, original.cloned()).is_err());
            assert!(backup::write(&mut bad[..i], doc.snapshot(), original.map(Arc::as_ref)).is_err());
        }
        let extended = [&payload[..], b"x"].concat();
        assert!(decode(&extended, original).is_err());
        assert!(backup::verify(&extended[..], len, base_len, Enc::Utf8).is_err());
        assert!(backup::read(&extended[..], len, original.cloned()).is_err());
        for size in [0, len - 1, len + 1, backup::MAX_BYTES + 1, u64::MAX] {
            assert!(backup::read(&payload[..], size, original.cloned()).is_err());
        }
        assert!(decode(&payload, if original.is_none() { Some(&base) } else { None }).is_err());
    }
    let other = Source::from_bytes(b"one\ntwo".to_vec(), Enc::Utf8);
    assert!(backup::write(io::sink(), doc.snapshot(), Some(&other)).is_err());
}

#[test]
fn valid_checksum_does_not_excuse_invalid_ranges_or_metadata() {
    let base = Source::from_bytes(b"abcdefgh".to_vec(), Enc::Utf16Le);
    let s = Snapshot::from_source(base.clone(), Enc::Utf16Le);
    let mut bytes = encode(&s, Some(&base));
    bytes.truncate(25);
    let fixture = |header: &[u8], ranges: &[(u64, u64)], literal: &[u8]| {
        let mut data = header.to_vec();
        for (off, len) in ranges {
            data.extend(off.to_le_bytes());
            data.extend(len.to_le_bytes());
        }
        data.extend(literal);
        data.extend(checksum(&data).to_le_bytes());
        data
    };
    let ok = [(0, 4), (4, 4)];
    assert!(decode(&fixture(&bytes, &ok, &[]), Some(&base)).is_ok());
    for (pos, value) in [(7, 2), (8, 0), (8, 255), (9, 0), (17, 7)] {
        let mut header = bytes.clone();
        header[pos] = value;
        assert!(decode(&fixture(&header, &ok, &[]), Some(&base)).is_err());
    }
    let mut huge = bytes.clone();
    huge[9..17].copy_from_slice(&u64::MAX.to_le_bytes());
    assert!(decode(&fixture(&huge, &ok, &[]), Some(&base)).is_err());
    for ranges in [
        [(0, 0), (0, 8)],
        [(0, 6), (4, 2)],
        [(4, 4), (0, 4)],
        [(0, 4), (6, 4)],
        [(0, 4), (u64::MAX - 1, 4)],
        [(0, 4), (4, u64::MAX)],
        [(1, 2), (2, 6)],
        [(0, 3), (3, 5)],
        [(0, 8), (0, 2)],
    ] {
        let bad = fixture(&bytes, &ranges, &[]);
        assert!(decode(&bad, Some(&base)).is_err());
        assert!(backup::verify(&bad[..], bad.len() as u64, Some(base.len()), Enc::Utf16Le).is_err());
    }
    for literal in [&b"short"[..], b"extra byte"] {
        assert!(decode(&fixture(&bytes, &[(u64::MAX, 8)], literal), Some(&base)).is_err());
    }
    let mut full = encode(&s, None);
    full.truncate(25);
    full[9..17].copy_from_slice(&(SMALL_FILE + 1).to_le_bytes());
    assert!(decode(&fixture(&full, &[], &[]), None).is_err());
}

#[test]
fn short_io_is_retried_and_flush_errors_propagate() {
    struct Short(Vec<u8>, bool);
    impl Write for Short {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            assert!(b.len() <= PAGE);
            let n = b.len().min(31);
            self.0.extend(&b[..n]);
            Ok(n)
        }
        fn flush(&mut self) -> io::Result<()> {
            if self.1 {
                Err(io::ErrorKind::StorageFull.into())
            } else {
                Ok(())
            }
        }
    }
    struct Reader<'a>(&'a [u8]);
    impl Read for Reader<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            assert!(buf.len() <= PAGE);
            let n = buf.len().min(17);
            self.0.read(&mut buf[..n])
        }
    }
    let base = Source::from_bytes(b"zero".to_vec(), Enc::Utf8);
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Utf8));
    doc.edit(1, 3, &vec![b'z'; PAGE * 2 + 9], 1, EditKind::Single);
    for original in [None, Some(&base)] {
        let mut out = Short(Vec::new(), false);
        backup::write(&mut out, doc.snapshot(), original.map(Arc::as_ref)).unwrap();
        let data = out.0;
        assert_eq!(data, encode(doc.snapshot(), original.map(Arc::as_ref)));
        let base_len = original.map(|src| src.len());
        let len = backup::verify(Reader(&data), data.len() as u64, base_len, Enc::Utf8).unwrap();
        assert_eq!(len, doc.snapshot().len());
        let (restored, _) = backup::read(Reader(&data), data.len() as u64, original.cloned()).unwrap();
        assert_eq!(restored.len(), doc.snapshot().len());
        let err = backup::write(Short(Vec::new(), true), doc.snapshot(), original.map(Arc::as_ref)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::StorageFull);
    }
}

#[test]
fn repeated_edits_restore_the_selected_revision() {
    let mut state = 0xABCDE12345u64;
    let mut random = |n: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % n
    };
    for enc in Enc::ALL {
        let mut data = enc.encode(&"a\n小b\r\n".repeat(200)).unwrap();
        let base = Source::from_bytes(data.clone(), enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        let u = enc.unit() as u64;
        for i in 0..500 {
            let len = data.len() as u64;
            let start = random(len / u + 1) * u;
            let end = (start + random(5) * u).min(len);
            let text = enc.encode(["", "文", "xy", "\n", "a\r\n"][random(5) as usize]).unwrap();
            doc.edit(start, end, &text, start, EditKind::Single);
            data.splice(start as usize..end as usize, text);
            if i % 31 == 0 || i == 499 {
                let payload = encode(doc.snapshot(), Some(&base));
                let (snap, _) = decode(&payload, Some(&base)).unwrap();
                assert_eq!(snap.read(0, snap.len(), Access::Block).unwrap(), data);
                assert_eq!(snap.newlines(), Some(enc.count_newlines(&data)));
                let line = random(snap.newlines().unwrap() + 1) + 1;
                assert_eq!(snap.line_start(line, Access::Block), enc.after_nth_newline(&data, line).map(|v| v as u64));
            }
        }
    }
}

#[test]
fn verification_checks_the_session_encoding_and_expected_base() {
    let src = Source::from_bytes(b"base".to_vec(), Enc::Big5);
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Big5));
    doc.edit(1, 1, b"added", 0, EditKind::Single);
    for base in [None, Some(&*src)] {
        let bytes = encode(doc.snapshot(), base);
        let verify = |len, enc| backup::verify(&bytes[..], bytes.len() as u64, len, enc);
        let expected = base.map(Source::len);
        assert_eq!(verify(expected, Enc::Big5).unwrap(), 9);
        assert!(verify(expected, Enc::Utf8).is_err());
        assert!(verify(Some(3), Enc::Big5).is_err());
        assert!(verify(Some(u64::MAX), Enc::Big5).is_err());
        assert!(verify(if base.is_some() { None } else { Some(4) }, Enc::Big5).is_err());
    }
}

#[test]
fn a_delta_after_replacing_literal_feff_preserves_the_first_text_bytes() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let src = Source::from_bytes(enc.encode("x\u{feff}test").unwrap(), enc);
        let mut doc = Document::new(Snapshot::from_source(src, enc));
        doc.edit(0, enc.unit() as u64, b"", 0, EditKind::Single);
        let (restored, base) = decode(&encode(doc.snapshot(), None), None).unwrap();
        assert_eq!(restored.signature(), Some(0));
        for replacement in ["", "a", "漢", "\u{feff}"] {
            let mut doc = Document::new(restored.clone());
            let len = enc.encode("\u{feff}").unwrap().len() as u64;
            doc.edit(0, len, &enc.encode(replacement).unwrap(), 0, EditKind::Single);
            let delta = encode(doc.snapshot(), Some(&base));
            let (s, _) = decode(&delta, Some(&base)).unwrap();
            assert_eq!(s.signature(), Some(0));
            assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), enc.encode(&format!("{replacement}test")).unwrap());
        }
    }
}

#[test]
fn a_truncated_base_cannot_supply_a_short_piece_to_a_delta() {
    let path = support::TempFile::new("short-delta", b"abcdefgh");
    let base = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), 8, Arc::new(|| {}));
    assert!(base.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|_| {}));
    let snap = Snapshot::from_source(base.clone(), Enc::Utf8);
    let delta = encode(&snap, Some(&base));
    base.drop_pages();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(1).unwrap();
    assert!(snap.read(0, 8, Access::Block).is_none());
    assert_eq!(decode(&delta, Some(&base)).err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
}

#[test]
fn a_cr_document_rejects_lf_before_mutating_history_or_publishing_a_draft() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Big5, Enc::Gb18030] {
        let src = Source::from_bytes(enc.encode("a\rb").unwrap(), enc);
        let mut doc = Document::new(Snapshot::from_source(src.clone(), enc));
        let at = enc.unit() as u64;
        let valid = enc.encode(if enc.unit() == 2 { "\u{010a}" } else { "\r" }).unwrap();
        doc.check_edit(at, at, &valid).unwrap();
        doc.try_edit(at, at, &valid, at, EditKind::Single).unwrap();
        assert!(doc.undo(0).is_some());
        let before = doc.snapshot().clone();
        let state = (doc.revision(), doc.history_bytes());
        for ending in ["\n", "\r\n", "before\nafter"] {
            let inserted = enc.encode(ending).unwrap();
            assert_eq!(before.can_splice(at, at, &inserted, Access::Block), Some(false), "{enc:?}");
            let preflight = doc.check_edit(at, at, &inserted).unwrap_err();
            assert_eq!(preflight.kind(), io::ErrorKind::InvalidInput);
            let error = doc.try_edit(at, at, &inserted, at, EditKind::Single).unwrap_err();
            assert_eq!(error.to_string(), preflight.to_string());
            assert!(doc.snapshot().same_as(&before));
            assert_eq!((doc.revision(), doc.history_bytes()), state);
        }
        assert!(doc.redo(0).is_some());
        for original in [None, Some(&src)] {
            let snap = doc.snapshot();
            let bytes = encode(snap, original.map(Arc::as_ref));
            let n = backup::verify(&bytes[..], bytes.len() as u64, original.map(|s| s.len()), enc).unwrap();
            let (restored, _) = decode(&bytes, original).unwrap();
            assert!(restored.cr_only());
            assert_eq!(restored.newlines(), snap.newlines());
            assert_eq!(restored.read(0, n, Access::Block), snap.read(0, n, Access::Block));
        }
    }
}

#[test]
fn a_late_cr_index_cannot_publish_a_contradictory_backup() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let bytes = enc.encode("a\rb").unwrap();
        let path = support::TempFile::new("late-cr", &bytes);
        let src = Source::from_file(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
        let mut doc = Document::new(Snapshot::from_source(src.clone(), enc));
        let at = enc.unit() as u64;
        let change = fastedit_core::batch::Change { start: at, end: at, text: "x\ny" };
        let insert = enc.encode(change.text).unwrap();
        let revision = doc.revision();
        assert_eq!(doc.try_edit(at, at, &insert, at, EditKind::Single).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert_eq!(doc.snapshot().can_splice(at, at, &insert, Access::Block), None);
        assert!(doc.snapshot().prepare(&[change], &Default::default()).is_err());
        assert_eq!(doc.revision(), revision);
        assert!(!doc.dirty() && !doc.has_history());
        assert!(src.build_index(enc, 1, &AtomicBool::new(false), &|_| {}));
        assert!(doc.snapshot().cr_only());
        assert_eq!(doc.try_edit(at, at, &insert, at, EditKind::Single).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(doc.snapshot().can_splice(at, at, &insert, Access::Block), Some(false));
        assert!(doc.snapshot().prepare(&[change], &Default::default()).is_err());
        assert_eq!(doc.revision(), revision);
        doc.try_edit(at, at, &enc.encode("x\ry").unwrap(), at, EditKind::Single).unwrap();
        let expected = enc.encode("ax\ry\rb").unwrap();
        for original in [None, Some(&src)] {
            let data = encode(doc.snapshot(), original.map(Arc::as_ref));
            let (restored, _) = decode(&data, original).unwrap();
            assert_eq!(restored.read(0, restored.len(), Access::Block).unwrap(), expected);
            assert!(restored.cr_only());
            assert_eq!(restored.newlines(), Some(2));
        }
        assert!(doc.undo(0).is_some());
        assert_eq!(doc.snapshot().read(0, doc.snapshot().len(), Access::Block).unwrap(), bytes);
        assert!(backup::write(io::sink(), doc.snapshot(), None).is_ok());
        assert!(doc.redo(0).is_some());
        assert_eq!(doc.snapshot().read(0, doc.snapshot().len(), Access::Block).unwrap(), expected);
    }
}

#[test]
fn verification_rejects_a_full_lf_document_tagged_as_cr_even_with_a_valid_checksum() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let snap = Snapshot::from_source(Source::from_bytes(enc.encode("a\nb").unwrap(), enc), enc);
        let mut data = encode(&snap, None);
        data[8] |= 0x40;
        let body = data.len() - 4;
        let sum = checksum(&data[..body]);
        data[body..].copy_from_slice(&sum.to_le_bytes());
        assert!(decode(&data, None).is_err());
        assert!(backup::verify(&data[..], data.len() as u64, None, enc).is_err());
    }
}

#[test]
fn a_cr_delta_checks_its_added_bytes_even_with_a_valid_checksum() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let base = Source::from_bytes(enc.encode("base\r").unwrap(), enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        let at = base.len();
        doc.try_edit(at, at, &enc.encode("x\r").unwrap(), at, EditKind::Single).unwrap();
        let mut data = encode(doc.snapshot(), Some(&base));
        let body = data.len() - 4;
        let lf = enc.encode("\n").unwrap();
        data[body - lf.len()..body].copy_from_slice(&lf);
        let sum = checksum(&data[..body]);
        data[body..].copy_from_slice(&sum.to_le_bytes());
        assert!(backup::verify(&data[..], data.len() as u64, Some(base.len()), enc).is_err());
        assert!(decode(&data, Some(&base)).is_err());
    }
}

#[test]
fn a_lone_cr_left_after_editing_stays_text_across_full_and_delta_restores() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Big5] {
        let u = enc.unit() as u64;
        let base = Source::from_bytes(enc.encode("a\rb\n").unwrap(), enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        doc.try_edit(3 * u, 4 * u, b"", 3 * u, EditKind::Single).unwrap();
        let expected = enc.encode("a\rb").unwrap();
        assert_eq!(doc.snapshot().newlines(), Some(0));
        for original in [None, Some(&base)] {
            let data = encode(doc.snapshot(), original.map(Arc::as_ref));
            let (s, src) = decode(&data, original).unwrap();
            assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), expected);
            assert!(!s.cr_only());
            assert_eq!(s.newlines(), Some(0));
            assert_eq!(s.line_of(2 * u, Access::Block), Some(0));
            assert_eq!(s.line_start(1, Access::Block), None);
            assert_eq!(src.newlines_before(2 * u, enc, Access::Block), Some(0));
            round_trip(&s, None);
            let mut again = Document::new(s);
            again.try_edit(3 * u, 3 * u, &enc.encode("\n").unwrap(), 3 * u, EditKind::Single).unwrap();
            let next = again.snapshot();
            assert_eq!(next.newlines(), Some(1));
            round_trip(next, None);
            let delta = encode(next, Some(&src));
            // The application reindexes the saved base from its bytes on a later launch.
            let bytes = if original.is_some() { enc.encode("a\rb\n").unwrap() } else { expected.clone() };
            let fresh = Source::from_bytes(bytes, enc);
            let (restored, _) = decode(&delta, Some(&fresh)).unwrap();
            assert_eq!(restored.newlines(), Some(1));
            assert_eq!(restored.line_start(1, Access::Block), Some(4 * u));
            assert!(!restored.cr_only());
        }
    }
}

#[test]
fn ordinary_drafts_keep_their_header_and_inconsistent_break_flags_are_rejected() {
    for (text, flags) in [("ordinary", 0), ("", 0), ("a\rb\n", 0), ("a\rb", 0x40)] {
        let snap = Snapshot::from_source(Source::from_bytes(text.into(), Enc::Utf8), Enc::Utf8);
        let mut data = encode(&snap, None);
        assert_eq!(data[8] & 0xe0, flags);
        data[8] |= 0x80;
        let body = data.len() - 4;
        let sum = checksum(&data[..body]);
        data[body..].copy_from_slice(&sum.to_le_bytes());
        assert!(decode(&data, None).is_err());
        assert!(backup::verify(&data[..], data.len() as u64, None, Enc::Utf8).is_err());
    }
}

#[test]
fn an_unindexed_cr_source_is_not_a_confirmed_lf_document() {
    let bytes = b"a\rb";
    let path = support::TempFile::new("pending-cr", bytes);
    let src = Source::from_file(&path, std::fs::File::open(&path).unwrap(), 3, Arc::new(|| {}));
    let s = Snapshot::from_source(src, Enc::Utf8);
    let data = encode(&s, None);
    assert_eq!(data[8] & 0xe0, 0);
    let (loaded, _) = decode(&data, None).unwrap();
    assert!(loaded.cr_only());
    assert_eq!(loaded.line_start(1, Access::Block), Some(2));
}

#[test]
fn a_late_lf_in_the_base_keeps_both_backup_formats_readable() {
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let bytes = enc.encode(&format!("\r{}\n", "a".repeat(PAGE / enc.unit()))).unwrap();
        let path = support::TempFile::new("late-lf", &bytes);
        let base = Source::from_file(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        let added = enc.encode("added\n").unwrap();
        assert_eq!(doc.try_edit(0, 0, &added, 0, EditKind::Single).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!doc.has_history());
        assert!(base.build_index(enc, 2, &AtomicBool::new(false), &|_| {}));
        assert!(!doc.snapshot().cr_only());
        doc.try_edit(0, 0, &added, 0, EditKind::Single).unwrap();
        let expected = [added, bytes].concat();
        assert_eq!(doc.snapshot().read(0, doc.snapshot().len(), Access::Block).unwrap(), expected);
        round_trip(doc.snapshot(), Some(&base));
        round_trip(doc.snapshot(), None);
    }
}

#[test]
fn a_truncated_last_character_survives_both_backups() {
    for enc in [Enc::Utf16Le, Enc::Utf16Be] {
        let mut bytes = enc.encode("part").unwrap();
        bytes.push(0x91);
        let base = Source::from_bytes(bytes, enc);
        let mut doc = Document::new(Snapshot::from_source(base.clone(), enc));
        doc.try_edit(0, 0, &enc.encode("start").unwrap(), 0, EditKind::Single).unwrap();
        round_trip(doc.snapshot(), Some(&base));
        round_trip(doc.snapshot(), None);
    }
    let base = Source::from_bytes(vec![], Enc::Big5);
    let mut doc = Document::new(Snapshot::from_source(base.clone(), Enc::Big5));
    let mut bytes = vec![b'x'; PAGE - 1];
    bytes.extend([0xa4, 0x40, 0xa4]); // Pair across the chunk edge, then a lone lead.
    doc.try_edit(0, 0, &bytes, 0, EditKind::Single).unwrap();
    round_trip(doc.snapshot(), Some(&base));
    round_trip(doc.snapshot(), None);
}
