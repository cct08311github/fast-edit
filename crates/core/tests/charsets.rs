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
            let expected = whole(enc, codec, &[&[hi, lo], b"!"]);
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
    fn recompute_checksum(data: &mut [u8]) {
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
        let original = bytes.clone();
        recompute_checksum(&mut bytes);
        assert_eq!(bytes, original);
        assert_eq!(Session::decode(&bytes).unwrap(), session);
        // Only a session entry may have no encoding yet.
        bytes[33] = 0;
        recompute_checksum(&mut bytes);
        assert_eq!(Session::decode(&bytes).unwrap().tabs[0].enc, None);
        for id in [32, 255] {
            bytes[33] = id;
            recompute_checksum(&mut bytes);
            assert!(Session::decode(&bytes).is_err());
        }
        let source = Source::from_bytes(enc.encode("ab\r\n").unwrap(), enc);
        let s = Snapshot::from_source(source.clone(), enc);
        let mut doc = Document::new(s.clone());
        let at = enc.unit() as u64;
        assert!(doc.edit_many(&[Change { start: at, end: at, text: "12" }], at).unwrap());
        let cases = [(&s, "ab\r\n"), (doc.snapshot(), "a12b\r\n")];
        for (s, text, base) in cases.into_iter().flat_map(|(s, text)| [None, Some(source.clone())].map(|b| (s, text, b))) {
            let expected = enc.encode(text).unwrap();
            let mut data = vec![];
            backup::write(&mut data, s, base.as_deref()).unwrap();
            assert_eq!((&data[..8], data[8]), (&b"FEDIT-P\x01"[..], i as u8 + 1));
            let original = data.clone();
            recompute_checksum(&mut data);
            assert_eq!(data, original);
            let (restored, _) = backup::read(&data[..], data.len() as u64, base.clone()).unwrap();
            assert_eq!(restored.enc, enc);
            assert_eq!(restored.len(), expected.len() as u64);
            assert_eq!(restored.read(0, restored.len(), Access::Block).unwrap(), expected);
            // 32 is a flag with no encoding, 128 is an unassigned bit.
            for code in [0, 32, 128, 255] {
                data[8] = code;
                recompute_checksum(&mut data);
                assert!(backup::read(&data[..], data.len() as u64, base.clone()).is_err());
            }
        }
    }
}

/// The decoder's reading of the parts, each a character or whole characters,
/// except that a two-byte code it has no character for is one bad character.
fn whole(enc: Enc, codec: &'static rs::Encoding, parts: &[&[u8]]) -> String {
    let own = |p: &[u8]| {
        let lead = match enc {
            Enc::ShiftJis => matches!(p.first(), Some(0x81..=0x9F | 0xE0..=0xFC)),
            Enc::Big5 | Enc::EucKr => matches!(p.first(), Some(0x81..=0xFE)),
            _ => false,
        };
        let trail = |c: u8| if enc == Enc::EucKr { c.is_ascii_alphabetic() } else { (0x40..=0x7E).contains(&c) };
        lead && p.len() == 2 && trail(p[1]) && codec.decode_without_bom_handling_and_without_replacement(p).is_none()
    };
    let mut read = String::new();
    let mut plain = Vec::new();
    for &part in parts {
        if own(part) {
            read += &codec.decode_without_bom_handling(&plain).0;
            read.push('\u{fffd}');
            plain.clear();
        } else {
            plain.extend_from_slice(part);
        }
    }
    read += &codec.decode_without_bom_handling(&plain).0;
    read
}

/// Offsets and lengths agree with the characters, which are as `expected`.
fn matches_text(enc: Enc, bytes: &[u8], expected: &str) {
    let shown = enc.decode(bytes);
    assert_eq!(String::from_utf16(&shown.text).unwrap(), expected, "{enc:?} {bytes:02X?}");
    let mut at = 0;
    while at < bytes.len() {
        let (n, _) = enc.char_len(&bytes[at..]);
        assert_eq!(shown.offsets[shown.unit_at(at)], at as u32, "{enc:?} {bytes:02X?}");
        assert!(enc.is_boundary(bytes, at + n));
        at += n;
    }
    assert_eq!(at, bytes.len());
}

/// Characters, offsets and lengths are those of the decoder reading the whole string.
fn matches_codec(enc: Enc, codec: &'static rs::Encoding, bytes: &[u8]) {
    matches_text(enc, bytes, &codec.decode_without_bom_handling(bytes).0);
}

const DBCS: [(Enc, &rs::Encoding); 2] = [(Enc::Big5, rs::BIG5), (Enc::Gb18030, rs::GB18030)];

#[test]
fn all_big5_and_gb18030_pairs_match_whole_string_decoding() {
    for (enc, codec) in DBCS {
        let han = enc.encode("中").unwrap();
        for pair in 0..=u16::MAX {
            let pair = pair.to_be_bytes();
            for tail in [&b"!"[..], &han] {
                let bytes = [&han[..], &pair, tail, b"z"].concat();
                matches_text(enc, &bytes, &whole(enc, codec, &[&han, &pair, tail, b"z"]));
            }
        }
    }
}

#[test]
fn gb18030_four_byte_sequences_match_the_decoder_in_every_phase() {
    let (enc, codec) = DBCS[1];
    // Every well-formed shape, assigned or not.
    for a in 0x81..=0xFEu8 {
        for b in b'0'..=b'9' {
            for c in 0x81..=0xFEu8 {
                for d in b'0'..=b'9' {
                    let code = [a, b, c, d];
                    let valid = codec.decode_without_bom_handling_and_without_replacement(&code).is_some();
                    assert_eq!(enc.char_len(&code), (4, valid), "{code:02X?}");
                }
            }
        }
    }
    let han = enc.encode("中").unwrap();
    let firsts = [0x80, 0x81, 0x84, 0x90, 0xE3, 0xFE, 0xFF];
    let thirds = [0x00, b'A', b'0', 0x80, 0x81, 0xFE, 0xFF];
    let fourths = [0x00, b'A', b'0', b'9', 0x80, 0x81, 0xFF];
    for a in firsts {
        for c in thirds {
            for d in fourths {
                for lead in 0..4 {
                    let mut bytes = b"abc"[..lead].to_vec();
                    bytes.extend([a, b'1', c, d]);
                    bytes.extend([0x81, b'0', 0x81, b'1']);
                    bytes.extend_from_slice(&han);
                    bytes.push(b'z');
                    matches_codec(enc, codec, &bytes);
                }
            }
        }
    }
}

#[test]
fn a_gb18030_code_cut_off_by_the_end_reads_the_same_byte_by_byte_and_whole() {
    // The codec's own reading of a whole stream folds such a tail into one
    // error, digit and all. Here the digit stays, as before any other byte.
    for (tail, shown, bad) in [
        (&[0x81, b'0'][..], "\u{fffd}0", &[1][..]),
        (&[0x81, b'0', 0x81][..], "\u{fffd}0\u{fffd}", &[1, 3]),
    ] {
        let raw = [b"a".as_slice(), tail].concat();
        matches_text(Enc::Gb18030, &raw, &format!("a{shown}"));
        let mut walked = Vec::new();
        let mut at = 0;
        while at < raw.len() {
            let n = Enc::Gb18030.char_len(&raw[at..]).0;
            walked.extend(Enc::Gb18030.decode(&raw[at..at + n]).text);
            at += n;
        }
        assert_eq!(walked, Enc::Gb18030.decode(&raw).text);
        let (r, out) = run(&snapshot(Enc::Gb18030, raw), to(Enc::Utf8));
        assert_eq!(r.samples.iter().map(|p| p.offset).collect::<Vec<_>>(), bad);
        assert!(out.is_empty());
    }
}

#[test]
fn a_bad_sequence_hides_no_ascii_but_the_second_byte_of_a_two_byte_code() {
    // Below the trail range, a line end included, ASCII always stands.
    for (enc, lead) in [(Enc::Big5, 0x81), (Enc::Gb18030, 0xFF), (Enc::ShiftJis, 0x81), (Enc::EucKr, 0x81)] {
        for second in [b'\n', b'\r', b' ', b'?'] {
            let shown = enc.decode(&[lead, second]);
            assert_eq!((shown.text, shown.offsets), (vec![0xFFFD, u16::from(second)], vec![0, 1, 2]), "{enc:?}");
        }
    }
    for (enc, text) in [(Enc::Big5, [0x81, 0x7F]), (Enc::Gb18030, [0xFF, b'@']), (Enc::EucKr, [0xC9, b'@'])] {
        let shown = enc.decode(&text);
        assert_eq!((shown.text, shown.offsets), (vec![0xFFFD, u16::from(text[1])], vec![0, 1, 2]), "{enc:?}");
    }
    assert_eq!(Enc::Gb18030.decode(&[0x80]).text, ['€' as u16]);
    // Still not a lossless conversion: the encoder writes the euro sign as A2 E3.
    let s = snapshot(Enc::Gb18030, vec![0x80]);
    assert_eq!(run(&s, to(Enc::Utf8)).0.irreversible, 1);
    assert_eq!(run(&s, Target::Newlines(Eol::Lf)).1, [0x80]);
}

#[test]
fn a_two_byte_code_with_no_character_is_one_character_everywhere() {
    let cancel = AtomicBool::new(false);
    // As a company's own characters are in Big5.
    for (enc, code) in [(Enc::Big5, [0x81, b'A']), (Enc::ShiftJis, [0x85, b'A']), (Enc::EucKr, [0xC9, b'A'])] {
        let raw = [b"a".as_slice(), &code, b"A\r\n"].concat();
        let shown = enc.decode(&raw);
        assert_eq!(shown.text, "a\u{fffd}A\r\n".encode_utf16().collect::<Vec<_>>(), "{enc:?}");
        assert_eq!(shown.offsets, [0, 1, 3, 4, 5, 6]);
        assert_eq!(enc.char_len(&code), (2, false));
        assert_eq!(enc.snap(&raw, 2), 1);
        assert!(!enc.is_boundary(&raw, 2));
        let s = snapshot(enc, raw.clone());
        // Neither searched for, whatever the case, nor edited by half.
        for match_case in [false, true] {
            let q = Query::new("A", enc, match_case).unwrap();
            assert_eq!(q.next(&s, 0, &cancel).unwrap(), Some(if match_case { 3 } else { 0 }), "{enc:?}");
            assert_eq!(q.count(&s, 1, &cancel).unwrap(), Some(if match_case { 1 } else { 2 }));
            assert_eq!(q.prev(&s, 3, &cancel).unwrap(), (!match_case).then_some(0));
        }
        let mut d = Document::new(s);
        assert!(d.edit_many(&[Change { start: 2, end: 3, text: "" }], 0).is_err());
        assert!(d.edit_many(&[Change { start: 3, end: 4, text: "z" }], 0).unwrap());
        let s = d.snapshot();
        assert_eq!(s.read(0, s.len(), Access::Block).unwrap(), [b"a".as_slice(), &code, b"z\r\n"].concat());
        // It cannot be converted, and nothing of it passes as text.
        let (r, out) = run(s, to(Enc::Utf8));
        assert_eq!((r.invalid, r.errors, r.samples[0].offset), (1, 1, 1), "{enc:?}");
        assert!(out.is_empty());
        assert_eq!(run(s, Target::Newlines(Eol::Lf)).0.errors, 1);
        // A lead left at the end cannot take a letter typed after it.
        let s = snapshot(enc, vec![code[0]]);
        assert!(Document::new(s).edit_many(&[Change { start: 1, end: 1, text: "A" }], 0).is_err());
    }
}

#[test]
fn utf16_case_folding_leaves_characters_that_only_contain_a_zero_byte() {
    let cancel = AtomicBool::new(false);
    // Characters whose other byte is a letter: U+4100, U+5200 and so on, and the
    // surrogate pairs holding such a byte.
    let letters = (b'A'..=b'Z').chain(b'a'..=b'z');
    let mut confusable: Vec<(char, char)> =
        letters.clone().map(|c| (c, c ^ 0x20)).map(|(a, b)| {
            let ch = |c: u8| char::from_u32(u32::from(c) << 8).unwrap();
            (ch(a), ch(b))
        }).collect();
    assert_eq!(confusable.len(), 52);
    // D800 DC41 against D800 DC61: U+10041 and U+10061.
    confusable.extend(letters.map(|c| {
        let ch = |c: u8| char::from_u32(0x10000 + u32::from(c)).unwrap();
        (ch(c), ch(c ^ 0x20))
    }));
    for enc in [Enc::Utf16Le, Enc::Utf16Be] {
        for &(ch, other) in &confusable {
            let s = snapshot(enc, enc.encode(&format!("x a{other} A{ch}y")).unwrap());
            let q = Query::new(&format!("a{ch}"), enc, false).unwrap();
            let want = enc.encode(&format!("x a{other} ")).unwrap().len() as u64;
            assert_eq!(q.next(&s, 0, &cancel).unwrap(), Some(want), "{enc:?} {ch:?}");
            assert_eq!(q.count(&s, 1, &cancel).unwrap(), Some(1));
            // And the character by itself is literal, with no ASCII letter in it.
            let q = Query::new(&ch.to_string(), enc, false).unwrap();
            assert_eq!(q.count(&s, 1, &cancel).unwrap(), Some(1), "{enc:?} {ch:?}");
        }
    }
}

#[test]
fn public_character_queries_handle_empty_short_and_interior_offsets() {
    for enc in Enc::ALL.into_iter().chain([Enc::EucKr, Enc::ShiftJis, Enc::Windows1252]) {
        assert_eq!(enc.char_len(&[]), (0, false));
        assert!(enc.is_boundary(&[], 0));
        assert!(!enc.is_boundary(&[], 1));
        assert!(!enc.is_boundary(b"abc", usize::MAX));
        assert!(!enc.is_boundary(b"abc", 4));
        let data = enc.encode(if enc == Enc::Windows1252 { "a" } else { "字" }).unwrap();
        assert!(enc.is_boundary(&data, 0) && enc.is_boundary(&data, data.len()));
        for at in 1..data.len() {
            assert!(!enc.is_boundary(&data, at), "{enc:?} {at}");
        }
    }
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be] {
        let data = enc.encode("😀").unwrap();
        for at in 1..data.len() {
            assert!(!enc.is_boundary(&data, at));
        }
    }
    // The decoder consumes each malformed byte as one replacement.
    assert!(Enc::Utf8.is_boundary(&[0xc0, 0x80], 1));
}
