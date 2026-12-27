use encoding_rs as rs;
use fastedit_core::backup::{self, Checksum};
use fastedit_core::batch::Change;
use fastedit_core::convert::{convert, Eol, Report, Target};
use fastedit_core::search::Query;
use fastedit_core::session::{Entry, Session};
use fastedit_core::{Access, Document, Enc, Snapshot, Source};
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

// Version 1 disk IDs start at 1. ID 0 denotes an undecided encoding.
const CODES: &[(Enc, u32, &rs::Encoding)] = &[
    (Enc::Utf8, 65001, rs::UTF_8),
    (Enc::Utf16Le, 1200, rs::UTF_16LE),
    (Enc::Utf16Be, 1201, rs::UTF_16BE),
    (Enc::Big5, 950, rs::BIG5),
    (Enc::Gb18030, 936, rs::GB18030),
    (Enc::ShiftJis, 932, rs::SHIFT_JIS),
    (Enc::EucKr, 949, rs::EUC_KR),
    (Enc::Windows1250, 1250, rs::WINDOWS_1250),
    (Enc::Windows1251, 1251, rs::WINDOWS_1251),
    (Enc::Windows1252, 1252, rs::WINDOWS_1252),
    (Enc::Windows1253, 1253, rs::WINDOWS_1253),
    (Enc::Windows1254, 1254, rs::WINDOWS_1254),
    (Enc::Windows1255, 1255, rs::WINDOWS_1255),
    (Enc::Windows1256, 1256, rs::WINDOWS_1256),
    (Enc::Windows1257, 1257, rs::WINDOWS_1257),
    (Enc::Windows1258, 1258, rs::WINDOWS_1258),
    (Enc::Iso8859_2, 28592, rs::ISO_8859_2),
    (Enc::Iso8859_3, 28593, rs::ISO_8859_3),
    (Enc::Iso8859_4, 28594, rs::ISO_8859_4),
    (Enc::Iso8859_5, 28595, rs::ISO_8859_5),
    (Enc::Iso8859_6, 28596, rs::ISO_8859_6),
    (Enc::Iso8859_7, 28597, rs::ISO_8859_7),
    (Enc::Iso8859_8, 28598, rs::ISO_8859_8),
    (Enc::Iso8859_13, 28603, rs::ISO_8859_13),
    (Enc::Iso8859_14, 28604, rs::ISO_8859_14),
    (Enc::Iso8859_15, 28605, rs::ISO_8859_15),
    (Enc::Koi8R, 20866, rs::KOI8_R),
    (Enc::Koi8U, 21866, rs::KOI8_U),
    (Enc::MacCyrillic, 10007, rs::X_MAC_CYRILLIC),
    (Enc::Oem866, 866, rs::IBM866),
    (Enc::Windows874, 874, rs::WINDOWS_874),
];

fn snapshot(enc: Enc, bytes: Vec<u8>) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(bytes, enc), enc)
}

fn run(s: &Snapshot, target: Target) -> (Report, Vec<u8>) {
    let mut data = vec![];
    let r = convert(s, target, [0, 1, s.len()], &mut data, &AtomicBool::new(false)).unwrap();
    (r, data)
}

fn to(enc: Enc) -> Target {
    Target::Encoding { enc, bom: false }
}

fn round_trip(enc: Enc, raw: Vec<u8>, text: &str) {
    let (r, utf8) = run(&snapshot(enc, raw.clone()), to(Enc::Utf8));
    assert_eq!(r.errors, 0, "{enc:?} {:?}", r.samples);
    assert_eq!(utf8, text.as_bytes(), "{enc:?}");
    let (r, back) = run(&snapshot(Enc::Utf8, utf8), to(enc));
    assert_eq!(r.errors, 0, "{enc:?} {:?}", r.samples);
    assert_eq!(back, raw, "{enc:?}");
}

#[test]
fn explicit_charsets_do_not_expand_automatic_detection_or_duplicate_aliases() {
    assert_eq!(Enc::ALL, [Enc::Utf8, Enc::Big5, Enc::Gb18030, Enc::Utf16Le, Enc::Utf16Be]);
    let mut keys = HashSet::new();
    let mut names = HashSet::new();
    for (i, &(enc, cp, _)) in CODES.iter().enumerate() {
        assert_eq!(Enc::from_code_page(cp), Some(enc));
        assert_eq!(enc.is_legacy(), i >= 3);
        assert!(names.insert(enc.name()));
        assert!(keys.insert(enc.key()));
        assert!(enc.key().bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'));
    }
    assert_eq!(Enc::EXTRA, CODES[5..].iter().map(|e| e.0).collect::<Vec<_>>().as_slice());
    assert_eq!(Enc::from_code_page(54936), Some(Enc::Gb18030));
    assert_eq!(Enc::from_code_page(51949), Some(Enc::EucKr));
    assert_eq!(Enc::from_code_page(28591), Some(Enc::Windows1252));
    assert_eq!(Enc::from_code_page(28599), Some(Enc::Windows1254));
    for unknown in [0, 437, 850, 1259, u32::MAX] {
        assert_eq!(Enc::from_code_page(unknown), None);
    }
    assert!(Enc::Windows1252.name().contains("ISO 8859-1"));
    assert!(Enc::Windows1254.name().contains("ISO 8859-9"));
    assert!(Enc::Windows874.name().contains("TIS-620"));
    assert!(Enc::EucKr.name().contains("949"));
}

#[test]
fn utf8_display_preserves_byte_offsets_for_every_scalar_and_broken_suffixes() {
    let check = |s: &str| {
        let d = Enc::Utf8.decode(s.as_bytes());
        assert!(d.text.iter().copied().eq(s.encode_utf16()));
        let offsets = s.char_indices().flat_map(|(i, c)| std::iter::repeat_n(i as u32, c.len_utf16()));
        assert!(d.offsets.iter().copied().eq(offsets.chain([s.len() as u32])));
        // An invalid byte forces the general decoder. Neither the units nor
        // their offsets before that byte may differ between the two paths.
        let mut broken = s.as_bytes().to_vec();
        broken.extend([0xff, 0xe2, 0x82]);
        let fallback = Enc::Utf8.decode(&broken);
        assert_eq!(&fallback.text[..d.text.len()], d.text);
        assert_eq!(&fallback.offsets[..d.offsets.len()], d.offsets);
        assert_eq!(&fallback.text[d.text.len()..], [0xfffd; 3]);
        let end = s.len() as u32;
        assert_eq!(&fallback.offsets[d.offsets.len()..], [end + 1, end + 2, end + 3]);
    };
    check("");
    check(&"abc\t\r\n\0\u{7f}".repeat(256));
    check("\u{feff}A中\u{301}🌟\u{e0100}\u{200d}字");
    for first in (0..=0x10ffff).step_by(1024) {
        check(&(first..first + 1024).filter_map(char::from_u32).collect::<String>());
    }
}

#[test]
fn malformed_utf8_preserves_each_bad_byte_and_resumes_at_the_next_scalar() {
    for invalid in [
        &[0xc0, 0x80][..], &[0xed, 0xa0, 0x80], &[0xf4, 0x90, 0x80, 0x80], &[0xe4, 0xb8],
        &[0x80], &[0xff], &[0xf0, 0x90, 0x80], &[0xe0, 0x80, 0x80],
    ] {
        let mut row = "文".repeat(682).into_bytes();
        row.extend(invalid);
        row.extend("😀A".as_bytes());
        let d = Enc::Utf8.decode(&row);
        let next = 682 + invalid.len();
        assert_eq!(&d.text[..682], ['文' as u16; 682]);
        assert!(d.offsets[..682].iter().copied().eq((0..682).map(|i| i * 3)));
        assert_eq!(&d.text[682..next], vec![0xfffd; invalid.len()]);
        assert_eq!(&d.text[next..], "😀A".encode_utf16().collect::<Vec<_>>());
        let at = 2046 + invalid.len() as u32;
        assert!(d.offsets[682..next].iter().copied().eq(2046..at));
        assert_eq!(&d.offsets[next..], [at, at, at + 4, at + 5]);
    }
}

#[test]
fn all_single_byte_assignments_match_the_codec_and_keep_offsets() {
    for &(enc, _, codec) in &CODES[7..] {
        let bytes: Vec<u8> = (0..=255).collect();
        let display = enc.decode(&bytes);
        assert_eq!(display.offsets, (0..=256).collect::<Vec<_>>(), "{enc:?}");
        assert_eq!(String::from_utf16(&display.text).unwrap(), codec.decode_without_bom_handling(&bytes).0);
        let (mut valid, mut text, mut invalid) = (Vec::new(), String::new(), 0);
        for &byte in &bytes {
            let code = [byte];
            let decoded = codec.decode_without_bom_handling_and_without_replacement(&code);
            assert_eq!(enc.char_len(&code), (1, decoded.is_some()));
            if let Some(s) = decoded {
                assert_eq!(enc.encode(&s).unwrap(), code, "{enc:?}");
                valid.push(byte);
                text.push_str(&s);
            } else {
                invalid += 1;
            }
        }
        let (r, _) = run(&snapshot(enc, bytes), to(Enc::Utf8));
        assert_eq!((r.invalid, r.errors), (invalid, invalid));
        round_trip(enc, valid, &text);
    }
}

#[test]
fn all_shift_jis_and_korean_pairs_match_whole_string_decoding() {
    for &(enc, _, codec) in &CODES[5..7] {
        let (mut valid, mut text, mut aliases) = (Vec::new(), String::new(), Vec::new());
        for pair in 0..=u16::MAX {
            let [hi, lo] = pair.to_be_bytes();
            let bytes = [hi, lo, b'!'];
            let decoded = enc.decode(&bytes);
            let expected = codec.decode_without_bom_handling(&bytes).0;
            assert_eq!(String::from_utf16(&decoded.text).unwrap(), expected, "{enc:?} {pair:04X}");
            let (n, ok) = enc.char_len(&bytes);
            assert_eq!(decoded.offsets[1], n as u32);
            assert_eq!(enc.snap(&bytes, 1), usize::from(n == 1));
            assert_eq!(enc.is_boundary(&bytes, 1), n == 1);
            if ok && n == 2 {
                let s = expected.strip_suffix('!').unwrap();
                let code = [hi, lo];
                if codec.encode(s).0.as_ref() == code {
                    valid.extend(code);
                    text.push_str(s);
                } else {
                    aliases.extend(code);
                }
            }
        }
        round_trip(enc, valid, &text);
        let n = aliases.len() as u64 / 2;
        let s = snapshot(enc, aliases.clone());
        let (r, _) = run(&s, to(Enc::Utf8));
        assert_eq!((r.irreversible, r.errors), (n, n));
        let (r, raw) = run(&s, Target::Newlines(Eol::Cr));
        assert_eq!(r.errors, 0);
        assert_eq!(raw, aliases);
    }
}

#[test]
fn aliases_are_rejected_on_typing_search_replacement_and_conversion() {
    for (enc, alias) in [(Enc::ShiftJis, '¥'), (Enc::ShiftJis, '‾'), (Enc::ShiftJis, '−'), (Enc::Gb18030, '\u{e843}')]
    {
        let text = format!("{}{alias}😀", "a".repeat(8191));
        assert_eq!(enc.encode(&text), Err(alias));
        assert!(matches!(Query::new(&text, enc, true), Err(c) if c == alias));
        let mut d = Document::new(snapshot(enc, b"ok".to_vec()));
        assert!(d.edit_many(&[Change { start: 0, end: 1, text: &text }], 0).is_err());
        assert!(!d.dirty() && !d.has_history());
        let (r, _) = run(&snapshot(Enc::Utf8, alias.to_string().into_bytes()), to(enc));
        assert_eq!(r.irreversible, 1);
    }
}

#[test]
fn odd_offsets_and_kana_are_real_characters_but_trails_are_not() {
    let cancel = AtomicBool::new(false);
    for (enc, text, needle) in [(Enc::Windows1252, "A€B", "€"), (Enc::ShiftJis, "Aｶﾅ漢字", "ｶﾅ")] {
        let s = snapshot(enc, enc.encode(text).unwrap());
        let q = Query::new(needle, enc, true).unwrap();
        assert_eq!(q.next(&s, 0, &cancel).unwrap(), Some(1));
        assert_eq!(q.prev(&s, s.len(), &cancel).unwrap(), Some(1));
        assert_eq!(q.count(&s, 2, &cancel).unwrap(), Some(1));
        let mut d = Document::new(s);
        let change = Change { start: 1, end: 1 + q.len(), text: "z" };
        assert!(d.edit_many(&[change], 0).unwrap());
        let s = d.snapshot();
        let expected = text.replace(needle, "z");
        assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), enc.encode(&expected).unwrap());
    }
    for enc in [Enc::EucKr, Enc::ShiftJis] {
        let s = snapshot(enc, vec![0x81, b'A', b'a', 0x81, b'0', b'A', 0x81]);
        let q = Query::new("a", enc, false).unwrap();
        assert_eq!(q.count(&s, 2, &cancel).unwrap(), Some(2));
        assert_eq!(q.next(&s, 1, &cancel).unwrap(), Some(2));
        assert_eq!(q.prev(&s, s.len(), &cancel).unwrap(), Some(5));
        assert_eq!(run(&s, to(Enc::Utf8)).0.invalid, 2);
        let mut d = Document::new(s);
        for at in [1, 7] {
            assert!(d.edit_many(&[Change { start: at, end: at, text: "A" }], 0).is_err());
        }
        assert!(!d.dirty());
    }
}

#[test]
fn unbroken_ambiguous_runs_keep_alignment_across_parallel_search_chunks() {
    let cancel = AtomicBool::new(false);
    let step = 4 << 20;
    for (enc, code) in [
        (Enc::Big5, &[0xA4, 0xA4][..]),
        (Enc::ShiftJis, &[0x81, 0x81]),
        (Enc::EucKr, &[0x81, 0x81]),
        (Enc::Gb18030, &[0x81, b'0', 0x81, b'0']),
    ] {
        let text = String::from_utf16(&enc.decode(code).text).unwrap();
        let q = Query::new(&text, enc, true).unwrap();
        let count = (step + 131072) / code.len();
        let mut bytes = vec![b'!'];
        bytes.extend(code.repeat(count));
        let s = snapshot(enc, bytes);
        let at = step as u64;
        assert_eq!(q.next(&s, at, &cancel).unwrap(), Some(at + 1));
        assert_eq!(q.prev(&s, at + 1, &cancel).unwrap(), Some(at + 1 - q.len()));
        assert_eq!(q.count(&s, 3, &cancel).unwrap(), Some(count as u64));
        assert_eq!(q.count(&s, 3, &AtomicBool::new(true)).unwrap(), None);
    }
}

#[test]
fn session_and_backup_ids_are_stable_and_unknown_codes_are_rejected() {
    fn invalidate(data: &mut [u8], index: usize) {
        data[index] = 32;
        let (prefix, crc) = data.split_at_mut(data.len() - 4);
        let mut sum = Checksum::default();
        sum.update(prefix);
        crc.copy_from_slice(&sum.finish().to_le_bytes());
    }
    for (i, &(enc, _, _)) in CODES.iter().enumerate() {
        let entry = Entry { enc: Some(enc), backup: Some([1; 16]), untitled: 1, ..Entry::default() };
        let session = Session { tabs: vec![entry], ..Session::default() };
        let mut bytes = session.encode().unwrap();
        assert_eq!((&bytes[..8], bytes[33]), (&b"FEDIT-S\x01"[..], i as u8 + 1));
        assert_eq!(Session::decode(&bytes).unwrap(), session);
        invalidate(&mut bytes, 33);
        assert!(Session::decode(&bytes).is_err());
        let source = Source::from_bytes(enc.encode("ab\r\n").unwrap(), enc);
        let s = Snapshot::from_source(source.clone(), enc);
        for base in [None, Some(source.clone())] {
            let mut data = vec![];
            backup::write(&mut data, &s, base.as_deref()).unwrap();
            assert_eq!((&data[..8], data[8]), (&b"FEDIT-P\x01"[..], i as u8 + 1));
            let (restored, _) = backup::read(&data[..], data.len() as u64, base.clone()).unwrap();
            assert_eq!(restored.enc, enc);
            invalidate(&mut data, 8);
            assert!(backup::read(&data[..], data.len() as u64, base).is_err());
        }
    }
}
