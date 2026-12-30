use fastedit_core::convert::{convert, Eol, Problem, ProblemKind, Report, Target};
use fastedit_core::{Document, EditKind, Enc, Snapshot, Source};
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};

fn snapshot(enc: Enc, data: Vec<u8>) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(data, enc), enc)
}

fn run(s: &Snapshot, target: Target, positions: [u64; 3]) -> (Report, Vec<u8>) {
    let mut bytes = vec![];
    let report = convert(s, target, positions, &mut bytes, &AtomicBool::new(false)).unwrap();
    if report.errors == 0 {
        assert_eq!(report.bytes, bytes.len() as u64);
    }
    (report, bytes)
}

fn encoding(enc: Enc) -> Target {
    Target::Encoding { enc, bom: false }
}

fn encoded(enc: Enc, bom: bool, text: &str) -> Vec<u8> {
    let mut bytes = enc.encode(if bom { "\u{feff}" } else { "" }).unwrap();
    bytes.extend(enc.encode(text).unwrap());
    bytes
}

#[test]
fn every_encoding_and_signature_combination() {
    for from in Enc::ALL.into_iter().chain(Enc::EXTRA) {
        for sig in [false, true] {
            if sig && from.is_legacy() {
                continue;
            }
            let mixed = match from {
                Enc::ShiftJis => "あ\r\nい\nう\rえ\0",
                Enc::EucKr => "가\r\n나\n다\r라\0",
                Enc::Windows1252 => "é\r\nñ\nç\rà\0",
                _ if Enc::ALL.contains(&from) => "甲\r\n乙\n丙\r丁\0",
                _ => "a\r\nb\nc\rd\0",
            };
            for text in ["", "abc", mixed] {
                let original = encoded(from, sig, text);
                let s = snapshot(from, original.clone());
                for enc in Enc::ALL.into_iter().chain(Enc::EXTRA) {
                    for bom in [false, true] {
                        let target = Target::Encoding { enc, bom };
                        let cancel = AtomicBool::new(false);
                        let check = convert(&s, target, [0; 3], &mut io::sink(), &cancel);
                        if bom && enc.is_legacy() {
                            assert_eq!(check.unwrap_err().kind(), io::ErrorKind::InvalidInput);
                            continue;
                        }
                        let (r, out) = run(&s, target, [0; 3]);
                        assert_eq!(r, check.unwrap());
                        if (Enc::EXTRA.contains(&from) || Enc::EXTRA.contains(&enc)) && enc.encode(text).is_err() {
                            assert!(r.errors > 0, "{from:?} to {enc:?}");
                            continue;
                        }
                        // All four hiragana in this sample use the Big5 extension plane.
                        let warnings = if from == Enc::ShiftJis && enc == Enc::Big5 && text == mixed { 4 } else { 0 };
                        assert_eq!((r.errors, r.warnings), (0, warnings), "{from:?} to {enc:?}");
                        assert_eq!(r.changed, from != enc || sig != bom);
                        assert_eq!(r.positions, [enc.bom(&out) as u64; 3]);
                        assert_eq!(out, encoded(enc, bom, text));
                        let (r, back) = run(&snapshot(enc, out), Target::Encoding { enc: from, bom: sig }, [0; 3]);
                        assert_eq!((r.errors, r.warnings), (0, warnings));
                        assert_eq!(back, original);
                    }
                }
            }
        }
    }
}

#[test]
fn positions_round_down_inside_bom_characters_and_crlf() {
    let data = encoded(Enc::Utf8, true, "😀\r\n中abc");
    let s = snapshot(Enc::Utf8, data);
    let to = Target::Encoding { enc: Enc::Utf16Le, bom: true };
    assert_eq!(run(&s, to, [1, 5, 8]).0.positions, [2, 2, 6]);
    assert_eq!(run(&s, to, [10, 14, u64::MAX]).0.positions, [10, 16, 18]);
    assert_eq!(run(&s, Target::Newlines(Eol::Lf), [7, 8, 9]).0.positions, [7, 7, 8]);
    let s = snapshot(Enc::Utf16Be, encoded(Enc::Utf16Be, true, "😀\r\n中abc"));
    assert_eq!(run(&s, encoding(Enc::Utf8), [5, 9, 17]).0.positions, [0, 4, 11]);
    let s = snapshot(Enc::Gb18030, encoded(Enc::Gb18030, false, "😀中"));
    assert_eq!(run(&s, encoding(Enc::Utf8), [5, 3, 6]).0.positions, [4, 0, 7]);
}

#[test]
fn exposed_or_inserted_feff_is_text_not_a_signature() {
    use fastedit_core::batch::Change;
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let mut d = Document::new(snapshot(enc, enc.encode("x\u{feff}z").unwrap()));
        let len = enc.unit() as u64;
        assert!(d.edit_many(&[Change { start: 0, end: len, text: "" }], len).unwrap());
        for _ in 0..2 {
            assert_eq!(d.snapshot().signature(), Some(0));
            let (r, _) = run(d.snapshot(), encoding(Enc::Utf16Le), [0; 3]);
            assert_eq!(r.irreversible, 1);
            let (r, _) = run(d.snapshot(), Target::Newlines(Eol::Lf), [0; 3]);
            assert_eq!(r.irreversible, 1);
            let (r, bytes) = run(d.snapshot(), Target::Encoding { enc: Enc::Utf16Le, bom: true }, [0; 3]);
            assert_eq!(r.errors, 0);
            assert_eq!(bytes, encoded(Enc::Utf16Le, true, "\u{feff}z"));
            let text = enc.encode("\u{feff}z").unwrap();
            d.edit(0, d.snapshot().len(), &text, 0, EditKind::Single);
        }
    }
}

#[test]
fn malformed_input_is_never_replaced() {
    for (enc, bytes, offsets) in [
        (Enc::Utf8, vec![0xFF, 0xC0, 0xAF, b'\n', 0xE2, 0x82], vec![0, 1, 2, 4, 5]),
        (Enc::Utf16Le, vec![1, 0xD8, b'\n', 0, 2, 0xDC, 1], vec![0, 4, 6]),
        (Enc::Utf16Be, vec![0xDB, 1, 0, b'\n', 0xDF, 2, 1], vec![0, 4, 6]),
        (Enc::Big5, vec![0xFF, b'\n', 0x81, 0x40, 0x81], vec![0, 2, 4]),
        (Enc::Gb18030, vec![0xFF, b'\n', 0xFE, b'9', 0xFE, b'9', 0x81], vec![0, 2, 6]),
    ] {
        let s = snapshot(enc, bytes);
        for target in [encoding(Enc::Utf8), Target::Newlines(Eol::Cr)] {
            let (r, out) = run(&s, target, [0; 3]);
            assert_eq!(r.errors, offsets.len() as u64, "{enc:?}");
            assert_eq!(r.invalid, r.errors);
            assert_eq!(r.lf, 1);
            assert!(out.is_empty());
            let found: Vec<_> = r.samples.iter().filter(|p| p.kind == ProblemKind::Invalid).map(|p| p.offset).collect();
            assert_eq!(found, offsets[..offsets.len().min(4)]);
        }
    }
}

#[test]
fn aggregate_every_problem_kind_even_when_samples_fill_up() {
    let mut bytes = vec![0xFF; 100_000];
    bytes.extend("😀".repeat(50_000).as_bytes());
    bytes.extend("€".repeat(10_000).as_bytes());
    let (r, _) = run(&snapshot(Enc::Utf8, bytes), encoding(Enc::Big5), [0; 3]);
    assert_eq!((r.invalid, r.unmappable, r.warnings, r.errors), (100_000, 50_000, 10_000, 150_000));
    assert_eq!(r.samples.len(), 12);
    assert!(r.samples.contains(&Problem { offset: 100_000, kind: ProblemKind::Unmappable('😀') }));
    assert!(r.samples.contains(&Problem { offset: 300_000, kind: ProblemKind::Big5Extension(0xA3E1) }));
}

#[test]
fn newline_edits_preserve_raw_bytes_and_signatures() {
    for enc in Enc::ALL.into_iter().chain(Enc::EXTRA) {
        let bom = !enc.is_legacy();
        let prefix = match enc {
            Enc::Utf16Le | Enc::Utf16Be => "\u{0a0d}\u{0d0a}",
            Enc::ShiftJis => "あ",
            Enc::EucKr => "가",
            Enc::Windows1252 => "é",
            _ if Enc::ALL.contains(&enc) => "中",
            _ => "x",
        };
        let source = format!("{prefix}\r\r\nA\nB\r\n\r");
        let s = snapshot(enc, encoded(enc, bom, &source));
        for (eol, separator) in [(Eol::CrLf, "\r\n"), (Eol::Lf, "\n"), (Eol::Cr, "\r")] {
            let (r, out) = run(&s, Target::Newlines(eol), [0; 3]);
            assert_eq!((r.crlf, r.lf, r.cr), (2, 1, 2));
            assert!(r.mixed() && r.changed);
            assert_eq!(r.errors, 0);
            let expected = [prefix, "", "A", "B", "", ""].join(separator);
            assert_eq!(out, encoded(enc, bom, &expected));
            let (r, again) = run(&snapshot(enc, out.clone()), Target::Newlines(eol), [0; 3]);
            assert!(!r.mixed() && !r.changed);
            assert_eq!(again, out);
        }
    }
}

#[test]
fn all_unicode_scalars_round_trip_through_both_utf16_orders() {
    let text: String = (0..=0x10FFFF).filter_map(char::from_u32).collect();
    let source = snapshot(Enc::Utf8, text.as_bytes().to_vec());
    for enc in [Enc::Utf16Le, Enc::Utf16Be] {
        let (r, data) = run(&source, encoding(enc), [0; 3]);
        assert_eq!(r.errors, 0);
        assert_eq!(data, enc.encode(&text).unwrap());
        let (r, back) = run(&snapshot(enc, data), encoding(Enc::Utf8), [0; 3]);
        assert_eq!(r.errors, 0);
        assert_eq!(back, text.as_bytes());
    }
}

#[test]
fn every_legacy_code_is_reversible_or_explicitly_rejected() {
    // Independently classify each structural code using the complete-string
    // codec APIs. Include unassigned slots and all four-byte GB18030 codes.
    for (enc, codec) in [(Enc::Big5, encoding_rs::BIG5), (Enc::Gb18030, encoding_rs::GB18030)] {
        let (mut valid, mut rejected, mut text) = (vec![], vec![], String::new());
        let (mut invalid, mut irreversible) = (0, 0);
        let mut classify = |code: &[u8]| {
            if let Some(s) = codec.decode_without_bom_handling_and_without_replacement(code) {
                if enc.encode(&s).as_deref() == Ok(code) {
                    valid.extend_from_slice(code);
                    text.push_str(&s);
                    return;
                }
                irreversible += 1;
            } else {
                invalid += 1;
            }
            rejected.extend_from_slice(code);
        };
        for hi in 0x81..=0xFE {
            for lo in 0x40..=0xFE {
                if lo <= 0x7E || lo >= if enc == Enc::Big5 { 0xA1 } else { 0x80 } {
                    classify(&[hi, lo]);
                }
            }
            if enc == Enc::Gb18030 {
                for a in b'0'..=b'9' {
                    for b in 0x81..=0xFE {
                        for c in b'0'..=b'9' {
                            classify(&[hi, a, b, c]);
                        }
                    }
                }
            }
        }
        assert!(invalid > 0 && irreversible > 0);
        let (r, decoded) = run(&snapshot(enc, valid.clone()), encoding(Enc::Utf8), [0; 3]);
        assert_eq!(r.errors, 0, "{enc:?} {:?}", r.samples);
        assert_eq!(decoded, text.as_bytes());
        let (reverse, back) = run(&snapshot(Enc::Utf8, decoded), encoding(enc), [0; 3]);
        assert_eq!(reverse.errors, 0);
        assert_eq!(reverse.warnings, r.warnings);
        assert_eq!(back, valid);
        let (r, _) = run(&snapshot(enc, rejected), encoding(Enc::Utf8), [0; 3]);
        assert_eq!((r.invalid, r.irreversible, r.unmappable), (invalid, irreversible, 0));
    }
}

#[test]
fn private_and_extended_big5_codes_are_flagged_in_both_directions() {
    let bytes = vec![0xA4, 0x40, 0xA3, 0xE1, 0xC8, 0xA4, 0xF9, 0xF9, 0xFE, 0xFE];
    let s = snapshot(Enc::Big5, bytes.clone());
    let (r, utf) = run(&s, encoding(Enc::Utf8), [0; 3]);
    assert_eq!((r.errors, r.warnings), (0, 4));
    assert_eq!(r.samples.iter().map(|p| p.offset).collect::<Vec<_>>(), [2, 4, 6, 8]);
    let (r, back) = run(&snapshot(Enc::Utf8, utf), encoding(Enc::Big5), [0; 3]);
    assert_eq!((r.errors, r.warnings), (0, 4));
    assert_eq!(back, bytes);
    // 81 40 has no character: one bad two-byte code, warned about like any other.
    let (r, _) = run(&snapshot(Enc::Big5, vec![0x81, 0x40, 0x88, 0x62]), encoding(Enc::Utf8), [0; 3]);
    assert_eq!((r.warnings, r.invalid, r.irreversible), (2, 1, 1));
    let (r, _) = run(&snapshot(Enc::Big5, vec![0x81, 0xA1]), encoding(Enc::Utf8), [0; 3]);
    assert_eq!((r.warnings, r.invalid), (1, 1));
}

#[test]
fn a_signature_split_across_output_characters_is_reported_before_any_write() {
    for (to, text, signature) in [
        (Enc::Windows1252, "ï»¿text", b"\xef\xbb\xbf".as_slice()),
        (Enc::Windows1252, "ÿþtext", b"\xff\xfe"),
        (Enc::Windows1252, "þÿtext", b"\xfe\xff"),
        (Enc::Utf16Le, "\u{bbef}\u{00bf}text", b"\xef\xbb\xbf"),
        (Enc::Utf16Be, "\u{efbb}\u{bf00}text", b"\xef\xbb\xbf"),
    ] {
        let expected = to.encode(text).unwrap();
        assert!(expected.starts_with(signature));
        for marked in [false, true] {
            let s = snapshot(Enc::Utf8, encoded(Enc::Utf8, marked, text));
            let (r, out) = run(&s, encoding(to), [0; 3]);
            assert_eq!((r.errors, r.irreversible), (1, 1), "{to:?}");
            assert_eq!(r.samples, [Problem { offset: if marked { 3 } else { 0 }, kind: ProblemKind::Irreversible }]);
            assert!(out.is_empty());
            if !to.is_legacy() {
                let (r, out) = run(&s, Target::Encoding { enc: to, bom: true }, [0; 3]);
                assert_eq!(r.errors, 0);
                assert_eq!(out, encoded(to, true, text));
            }
        }
        let inside = format!("a{text}");
        let (r, out) = run(&snapshot(Enc::Utf8, inside.as_bytes().to_vec()), encoding(to), [0; 3]);
        assert_eq!(r.errors, 0);
        assert_eq!(out, to.encode(&inside).unwrap());
    }
}

#[test]
fn aliases_and_unintended_signatures_cannot_silently_change_text() {
    let s = snapshot(Enc::Utf8, "\u{e843}\u{e5e5}".as_bytes().to_vec());
    let (r, _) = run(&s, encoding(Enc::Gb18030), [0; 3]);
    assert_eq!((r.irreversible, r.unmappable), (1, 1));
    for (enc, code) in [(Enc::Big5, [0x88, 0x62]), (Enc::Gb18030, [0xA3, 0xA0])] {
        let s = snapshot(enc, [code.as_slice(), b"\r\n"].concat());
        let (r, _) = run(&s, encoding(Enc::Utf8), [0; 3]);
        assert_eq!(r.irreversible, 1);
        let (r, output) = run(&s, Target::Newlines(Eol::Lf), [0; 3]);
        assert_eq!(r.errors, 0);
        assert_eq!(output, [code.as_slice(), b"\n"].concat());
    }
    let s = snapshot(Enc::Utf8, encoded(Enc::Utf8, true, "\u{feff}text"));
    let (r, _) = run(&s, encoding(Enc::Utf16Be), [0; 3]);
    assert_eq!(r.irreversible, 1);
    assert_eq!(r.samples[0].offset, 3);
    let (r, out) = run(&s, Target::Encoding { enc: Enc::Utf16Be, bom: true }, [0; 3]);
    assert_eq!(r.errors, 0);
    assert_eq!(out, encoded(Enc::Utf16Be, true, "\u{feff}text"));
    let opposite = snapshot(Enc::Utf8, "\u{fffe}x".as_bytes().to_vec());
    for enc in [Enc::Utf16Le, Enc::Utf16Be] {
        assert_eq!(run(&opposite, encoding(enc), [0; 3]).0.irreversible, 1);
    }
    // A failed first character cannot turn an interior U+FEFF into a BOM.
    let s = snapshot(Enc::Utf8, vec![0xFF, 0xEF, 0xBB, 0xBF]);
    assert_eq!(run(&s, encoding(Enc::Utf16Be), [0; 3]).0.errors, 1);
}

#[test]
fn block_and_piece_edges_do_not_split_a_character_or_crlf() {
    for enc in Enc::ALL.into_iter().chain([Enc::ShiftJis, Enc::EucKr, Enc::Windows1252]) {
        let symbol = match enc {
            Enc::Big5 => "許",
            Enc::ShiftJis => "あ",
            Enc::EucKr => "가",
            Enc::Windows1252 => "é",
            _ => "😀",
        };
        for split in [symbol, "\r\n"] {
            let bytes = enc.encode(split).unwrap();
            for overlap in (enc.unit()..bytes.len()).step_by(enc.unit()) {
                let count = (65536 - overlap) / enc.unit();
                let head = "x".repeat(count);
                let mut data = enc.encode(&head).unwrap();
                data.extend_from_slice(&bytes[..overlap]);
                let at = data.len() as u64;
                if split == "\r\n" {
                    // Retain the CR on the original side of the 64 KiB
                    // seam without making the source a CR-only document.
                    data.extend(enc.encode("x\n").unwrap());
                }
                let mut doc = Document::new(snapshot(enc, data));
                doc.try_edit(at, doc.snapshot().len(), &bytes[overlap..], at, EditKind::Single).unwrap();
                let end = doc.snapshot().len();
                let tail = enc.encode("tail\r").unwrap();
                doc.edit(end, end, &tail, end, EditKind::Single);
                let (r, output) = run(doc.snapshot(), encoding(Enc::Utf8), [at, end, u64::MAX]);
                assert_eq!(r.errors, 0);
                assert_eq!(output, format!("{head}{split}tail\r").as_bytes());
                assert_eq!(r.positions, [count as u64, (count + split.len()) as u64, r.bytes]);
                let (r, output) = run(doc.snapshot(), Target::Newlines(Eol::Lf), [at, end, 0]);
                let new = if split == "\r\n" { "\n" } else { split };
                assert_eq!(output, enc.encode(&format!("{head}{new}tail\n")).unwrap());
                assert_eq!(r.cr, 1);
                assert_eq!(r.crlf, u64::from(split == "\r\n"));
            }
        }
    }
}

#[test]
fn cancellation_and_write_errors_never_return_a_success_report() {
    struct Writer<'a>(&'a AtomicBool, usize);
    impl Write for Writer<'_> {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.1 += 1;
            self.0.store(true, Ordering::Relaxed);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let cancel = AtomicBool::new(true);
    let s = snapshot(Enc::Utf8, vec![b'x'; 300_000]);
    let mut w = Writer(&cancel, 0);
    let target = encoding(Enc::Utf16Le);
    let r = convert(&s, target, [0; 3], &mut w, &cancel).unwrap_err();
    assert_eq!((r.kind(), w.1), (io::ErrorKind::Interrupted, 0));
    cancel.store(false, Ordering::Relaxed);
    let r = convert(&s, target, [0; 3], &mut w, &cancel).unwrap_err();
    assert_eq!((r.kind(), w.1), (io::ErrorKind::Interrupted, 1));
    cancel.store(false, Ordering::Relaxed);
    let mut short = [0u8; 7];
    let r = convert(&s, target, [0; 3], &mut &mut short[..], &cancel).unwrap_err();
    assert_eq!(r.kind(), io::ErrorKind::WriteZero);
    assert_eq!(s.len(), 300_000);
}

#[test]
fn interrupted_writes_check_for_cancellation_and_buffered_errors_propagate() {
    struct Writer<'a> {
        cancel: Option<&'a AtomicBool>,
        calls: usize,
    }
    impl Write for Writer<'_> {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.calls += 1;
            if self.calls == 1 {
                if let Some(cancel) = self.cancel {
                    cancel.store(true, Ordering::Relaxed);
                }
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(bytes.len().min(2))
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::ErrorKind::StorageFull.into())
        }
    }
    let s = snapshot(Enc::Utf8, b"abcde".to_vec());
    let cancel = AtomicBool::new(false);
    let mut w = Writer { cancel: Some(&cancel), calls: 0 };
    let err = convert(&s, encoding(Enc::Utf8), [0; 3], &mut w, &cancel).unwrap_err();
    assert_eq!((err.kind(), w.calls), (io::ErrorKind::Interrupted, 1));
    cancel.store(false, Ordering::Relaxed);
    let mut w = Writer { cancel: None, calls: 0 };
    let err = convert(&s, encoding(Enc::Utf8), [0; 3], &mut w, &cancel).unwrap_err();
    assert_eq!((err.kind(), w.calls), (io::ErrorKind::StorageFull, 4));
}
