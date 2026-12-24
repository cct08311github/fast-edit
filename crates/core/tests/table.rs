//! Delimited text as a table. All data here is made up.

/// Shared by the groups of tests below.
mod common {
    use fastedit_core::table::*;
    use fastedit_core::{Enc, Snapshot, Source};
    use std::sync::atomic::AtomicBool;

    pub fn snap(bytes: &[u8], enc: Enc) -> Snapshot {
        Snapshot::from_source(Source::from_bytes(bytes.to_vec(), enc), enc)
    }
    pub fn build(bytes: &[u8], enc: Enc, delimiter: char, header: bool, limits: Limits) -> Table {
        let t = Table::new(snap(bytes, enc), delimiter, header, limits).unwrap();
        assert_ne!(t.build(&AtomicBool::new(false), &|_| {}).unwrap(), Indexed::Cancelled);
        t
    }
    pub fn csv(text: &str) -> Table {
        build(text.as_bytes(), Enc::Utf8, ',', false, Limits::default())
    }
    /// Every field of every data row, decoded.
    pub fn all(t: &Table) -> Vec<Vec<String>> {
        let mut out = Vec::new();
        t.visit(Rows::Range(0..t.rows()), None, &mut |_, c| {
            out.push(c.unwrap().iter().map(|v| decode(t.encoding(), v).into_owned()).collect());
            true
        })
        .unwrap();
        out
    }
    pub fn with_job<R>(f: impl FnOnce(&Job) -> R) -> R {
        let cancel = AtomicBool::new(false);
        f(&Job { threads: 4, cancel: &cancel, progress: &|_| {} })
    }
    pub struct Random(pub u64);
    impl Random {
        pub fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }
    pub fn encode(enc: Enc, s: &str) -> Vec<u8> {
        enc.encode(s).unwrap()
    }
}

mod format {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::{source::open_shared, Document, EditKind, Enc, Snapshot, Source};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn rows(t: &[&[&str]]) -> Vec<Vec<String>> {
        t.iter().map(|r| r.iter().map(|s| s.to_string()).collect()).collect()
    }
    fn flags(t: &Table) -> Vec<u8> {
        (0..t.rows()).map(|r| t.flags(r).0).collect()
    }

    #[test]
    fn quotes_line_breaks_and_empty_fields() {
        let t = csv("a,\"b,c\",\"d\ne\r\nf\",\"g\"\"h\"\r\n\"\",,x y,\rlast,1,2,3");
        assert_eq!(all(&t), rows(&[&["a", "b,c", "d\ne\r\nf", "g\"h"], &["", "", "x y", ""], &["last", "1", "2", "3"]]));
        assert_eq!(flags(&t), [0, 0, 0]);
        assert_eq!((t.columns(), t.expected_columns(), t.flagged_rows()), (4, 4, 0));
        assert_eq!(all(&csv("a\n\nb\n")), rows(&[&["a"], &[""], &["b"]]));
        assert_eq!(all(&csv("a,")), rows(&[&["a", ""]]));
        assert_eq!(csv("").rows(), 0);
        assert_eq!(build(b"\xEF\xBB\xBF", Enc::Utf8, ',', true, Limits::default()).rows(), 0);
    }

    #[test]
    fn header_and_byte_order_mark() {
        let mut t = build(b"\xEF\xBB\xBFid,name\n007,x\n", Enc::Utf8, ',', true, Limits::default());
        assert!(t.has_bom());
        assert_eq!(all(&t), rows(&[&["007", "x"]]));
        let h = t.header_cells(None).unwrap().unwrap();
        assert_eq!(h.iter().collect::<Vec<_>>(), [&b"id"[..], b"name"]);
        t.set_header(false);
        assert_eq!(t.rows(), 2);
        assert_eq!(t.text(0, 0).unwrap(), "id");
        assert_eq!(t.text(1, 9).unwrap(), "");
        assert!(t.text(2, 0).is_err() && t.text(usize::MAX, 0).is_err());
    }

    #[test]
    fn uneven_and_broken_rows_are_kept_and_marked() {
        let t = csv("a,b\n1\n1,2,3\n\"x\"y,\"1,2\"z\n\"ok\",2\n");
        assert_eq!(all(&t), rows(&[&["a", "b"], &["1"], &["1", "2", "3"], &["\"x\"y", "\"1,2\"z"], &["ok", "2"]]));
        assert_eq!(flags(&t), [0, RowFlags::RAGGED, RowFlags::RAGGED, RowFlags::BAD_QUOTE, 0]);
        assert_eq!((t.columns(), t.flagged_rows()), (3, 3));
    }

    #[test]
    fn a_stray_quote_does_not_swallow_the_file() {
        // Never closed.
        let t = csv("1,\"abc\n2,def\n3,ghi\n");
        assert_eq!(all(&t), rows(&[&["1", "\"abc"], &["2", "def"], &["3", "ghi"]]));
        assert_eq!(flags(&t), [RowFlags::UNCLOSED, 0, 0]);
        // The next quote opens a proper field further down.
        let t = csv("1,\"abc\n2,def\n3,\"g,h\"\n");
        assert_eq!(all(&t), rows(&[&["1", "\"abc"], &["2", "def"], &["3", "g,h"]]));
        assert_eq!(flags(&t), [RowFlags::UNCLOSED, 0, 0]);
        // Longer than a quoted field may be.
        let limits = Limits { max_quoted: 10, ..Limits::default() };
        let t = build(b"\"aaaa\nbbbbbbbbbbbb\",z\nc,d\n", Enc::Utf8, ',', false, limits);
        assert_eq!(all(&t), rows(&[&["\"aaaa"], &["bbbbbbbbbbbb\"", "z"], &["c", "d"]]));
        assert!(t.flags(0).has(RowFlags::UNCLOSED));
    }

    /// Characters whose second Big5 byte is `trail`.
    fn big5_with_trail(trail: u8) -> String {
        let found: String = ('\u{4E00}'..'\u{9FA5}')
            .filter(|c| Enc::Big5.encode(&c.to_string()).is_ok_and(|b| b.len() == 2 && b[1] == trail))
            .take(5)
            .collect();
        assert_eq!(found.chars().count(), 5);
        found
    }

    #[test]
    fn big5_second_bytes_are_not_delimiters() {
        let (backslash, bar) = (big5_with_trail(0x5C), big5_with_trail(0x7C));
        for delimiter in ['|', '\\', ',', '\t'] {
            let text = format!("{bar}{delimiter}{backslash}{delimiter}\"{bar}{delimiter}{backslash}\"\r\n{bar}{delimiter}1{delimiter}2\n");
            let t = build(&encode(Enc::Big5, &text), Enc::Big5, delimiter, false, Limits::default());
            let joined = format!("{bar}{delimiter}{backslash}");
            assert_eq!(all(&t), rows(&[&[&bar, &backslash, &joined], &[&bar, "1", "2"]]), "{delimiter:?}");
            assert_eq!(flags(&t), [0, 0]);
        }
    }

    #[test]
    fn utf16_and_other_delimiters() {
        // Characters whose bytes include those of a quote, comma and line feed.
        let odd = "\u{222C}\u{0A2C}\u{2C22}\u{0D0A}";
        for enc in [Enc::Utf16Le, Enc::Utf16Be] {
            for delimiter in [',', '¦', '😀'] {
                let text = format!("\u{FEFF}{odd}{delimiter}\"a{delimiter}\"\"b\nc\"\r\n1{delimiter}{odd}\n");
                let t = build(&encode(enc, &text), enc, delimiter, false, Limits::default());
                let quoted = format!("a{delimiter}\"b\nc");
                assert_eq!(all(&t), rows(&[&[odd, &quoted], &["1", odd]]), "{enc:?} {delimiter}");
                assert!(t.has_bom());
            }
        }
        for (enc, delimiter) in [(Enc::Utf8, '¦'), (Enc::Utf8, '｜'), (Enc::Big5, '｜'), (Enc::Gb18030, '｜'), (Enc::Utf8, '\u{1}')] {
            let text = format!("中{delimiter}\"文{delimiter}\"{delimiter}x\u{1F}y\n{delimiter}{delimiter}\n");
            let t = build(&encode(enc, &text), enc, delimiter, false, Limits::default());
            let quoted = format!("文{delimiter}");
            assert_eq!(all(&t), rows(&[&["中", &quoted, "x\u{1F}y"], &["", "", ""]]), "{enc:?} {delimiter:?}");
        }
        for delimiter in ['"', '\n', '\r', '\0', 'a', '7'] {
            assert!(Table::new(snap(b"x", Enc::Utf8), delimiter, false, Limits::default()).is_err());
        }
        assert!(Table::new(snap(b"x", Enc::Big5), '¦', false, Limits::default()).is_err());
    }

    /// The rules, written for clarity rather than speed.
    fn reference(text: &[u8], delimiter: u8, max_quoted: usize) -> Vec<(Vec<Vec<u8>>, u8)> {
        let ends = |c: Option<&u8>| c.is_none_or(|&c| c == delimiter || c == b'\r' || c == b'\n');
        let mut rows: Vec<(Vec<Vec<u8>>, u8)> = Vec::new();
        let (mut i, mut row, mut flags) = (0, Vec::new(), 0);
        while i < text.len() || !row.is_empty() {
            let mut from = i;
            let mut quoted = None;
            if text.get(i) == Some(&b'"') {
                from = i + 1;
                let (mut j, mut value, mut closed) = (i + 1, Vec::new(), false);
                while j < text.len() {
                    if text[j] != b'"' {
                        value.push(text[j]);
                        j += 1;
                        continue;
                    }
                    if j - i > max_quoted {
                        break;
                    }
                    if text.get(j + 1) == Some(&b'"') {
                        value.push(b'"');
                        j += 2;
                        continue;
                    }
                    if ends(text.get(j + 1)) {
                        quoted = Some((value.clone(), j + 1));
                        closed = true;
                    } else if !value.iter().any(|&c| c == b'\r' || c == b'\n') {
                        flags |= RowFlags::BAD_QUOTE;
                        from = j + 1;
                        closed = true;
                    }
                    break;
                }
                if !closed {
                    flags |= RowFlags::UNCLOSED;
                }
            }
            let (field, end) = quoted.unwrap_or_else(|| {
                let mut end = from;
                while !ends(text.get(end)) {
                    end += 1;
                }
                (text[i..end].to_vec(), end)
            });
            row.push(field);
            i = end;
            if text.get(i) == Some(&delimiter) {
                i += 1;
                if i == text.len() {
                    row.push(Vec::new());
                } else {
                    continue;
                }
            } else {
                i += match text.get(i) {
                    Some(b'\r') if text.get(i + 1) == Some(&b'\n') => 2,
                    Some(_) => 1,
                    None => 0,
                };
            }
            if rows.first().is_some_and(|f| f.0.len() != row.len()) {
                flags |= RowFlags::RAGGED;
            }
            rows.push((std::mem::take(&mut row), flags));
            flags = 0;
        }
        rows
    }

    fn found(t: &Table) -> Vec<(Vec<Vec<u8>>, u8)> {
        let mut out = Vec::new();
        t.visit(Rows::Range(0..t.rows()), None, &mut |i, c| {
            out.push((c.unwrap().iter().map(<[u8]>::to_vec).collect(), t.flags(i).0));
            true
        })
        .unwrap();
        out
    }

    #[test]
    fn matches_the_reference_at_every_chunk_size() {
        let pieces: [&[u8]; 9] = [b"a", b"bc", b",", b",", b"\"", b"\"", b"\n", b"\r", "中".as_bytes()];
        let mut r = Random(0x1234_5678);
        for round in 0..3000 {
            let text: Vec<u8> = (0..r.below(120)).flat_map(|_| pieces[r.below(pieces.len())].to_vec()).collect();
            let max_quoted = [3, 8, 1000][round % 3];
            let expected = reference(&text, b',', max_quoted);
            for chunk in [16, 17, 23, 64, 1 << 20] {
                let limits = Limits { max_quoted, chunk, ..Limits::default() };
                let t = build(&text, Enc::Utf8, ',', false, limits);
                assert_eq!(found(&t), expected, "{:?} chunk {chunk} quoted {max_quoted}", String::from_utf8_lossy(&text));
            }
        }
    }

    #[test]
    fn chunk_edges_do_not_show_in_other_encodings() {
        let text = format!("{0}|x|\"{0}|\n\"\"\"\r\n|{0}\n\"{0}\n", "功許育a");
        let long = text.repeat(20);
        for (enc, delimiter) in [(Enc::Big5, '|'), (Enc::Utf16Le, '|'), (Enc::Utf16Be, '功'), (Enc::Utf8, '功')] {
            let bytes = encode(enc, &long);
            let whole = found(&build(&bytes, enc, delimiter, false, Limits::default()));
            for chunk in 16..48 {
                let limits = Limits { chunk, ..Limits::default() };
                assert_eq!(found(&build(&bytes, enc, delimiter, false, limits)), whole, "{enc:?} {chunk}");
            }
        }
    }

    #[test]
    fn a_paged_file_and_an_edited_document_read_the_same() {
        let text: String = (0..30_000).map(|i| format!("{i:08},\"line\n{i}\",{}\n", "x".repeat(i % 60))).collect();
        let path = std::env::temp_dir().join(format!("fastedit-table-{}.csv", std::process::id()));
        std::fs::write(&path, &text).unwrap();
        let src = Source::from_file(&path, open_shared(&path).unwrap(), text.len() as u64, Arc::new(|| {}));
        let paged = Table::new(Snapshot::from_source(src, Enc::Utf8), ',', false, Limits::default()).unwrap();
        paged.build(&AtomicBool::new(false), &|_| {}).unwrap();
        let mut doc = Document::new(snap(text.as_bytes(), Enc::Utf8));
        doc.edit(0, 0, b"new,row,here\n", 0, EditKind::Single);
        let edited = Table::new(doc.snapshot().clone(), ',', false, Limits::default()).unwrap();
        edited.build(&AtomicBool::new(false), &|_| {}).unwrap();
        assert_eq!((paged.rows(), edited.rows()), (30_000, 30_001));
        assert_eq!(edited.text(0, 2).unwrap(), "here");
        // In order, backwards and scattered.
        let mut r = Random(7);
        let mut list: Vec<u32> = (0..2000).map(|_| r.below(30_000) as u32).collect();
        list.extend((0..100).rev());
        paged
            .visit(Rows::List(&list), Some(&[1, 0]), &mut |row, c| {
                let c = c.unwrap();
                assert_eq!(c.get(0), format!("line\n{row}").as_bytes());
                assert_eq!(c.get(1), format!("{row:08}").as_bytes());
                assert_eq!(edited.text(row + 1, 0).unwrap(), format!("{row:08}"));
                true
            })
            .unwrap();
        drop(paged);
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn rows_can_be_read_while_indexing_and_it_can_be_cancelled() {
        let text = "a,b\n".repeat(10_000);
        let limits = Limits { chunk: 64, ..Limits::default() };
        let t = Table::new(snap(text.as_bytes(), Enc::Utf8), ',', false, limits).unwrap();
        let cancel = AtomicBool::new(false);
        let ended = t.build(&cancel, &|done| {
            assert_eq!(t.rows() as u64, done / 4);
            assert_eq!(t.text(0, 1).unwrap(), "b");
            cancel.store(done >= 1024, Ordering::Relaxed);
        });
        assert_eq!(ended.unwrap(), Indexed::Cancelled);
        assert_eq!(t.rows(), 256);
        // It can be run again.
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(t.build(&cancel, &|_| {}).unwrap(), Indexed::Complete);
        assert_eq!(t.rows(), 10_000);
    }

    #[test]
    fn limits_on_rows_row_length_and_columns() {
        let limits = |max_rows| Limits { max_rows, ..Limits::default() };
        let text = "a\n".repeat(10);
        let cancel = AtomicBool::new(false);
        let t = Table::new(snap(text.as_bytes(), Enc::Utf8), ',', false, limits(3)).unwrap();
        assert_eq!(t.build(&cancel, &|_| {}).unwrap(), Indexed::RowLimit);
        assert_eq!(t.rows(), 3);
        let t = Table::new(snap(text.as_bytes(), Enc::Utf8), ',', false, limits(10)).unwrap();
        assert_eq!(t.build(&cancel, &|_| {}).unwrap(), Indexed::Complete);

        let long = format!("1,2\n{},3\n4,5\n", "x".repeat(100));
        let t = build(long.as_bytes(), Enc::Utf8, ',', false, Limits { max_row: 50, ..Limits::default() });
        assert_eq!(t.flags(1).0, RowFlags::TOO_LONG);
        assert!(t.text(1, 0).is_err());
        assert_eq!(t.text(2, 0).unwrap(), "4");

        let wide = format!("{}end\nshort\n", ",".repeat(1_000_000));
        let t = build(wide.as_bytes(), Enc::Utf8, ',', false, Limits::default());
        assert_eq!((t.columns(), t.rows()), (1_000_001, 2));
        assert_eq!(t.text(0, 1_000_000).unwrap(), "end");
        assert_eq!(t.text(1, usize::MAX).unwrap(), "");
        assert_eq!(all(&t)[0].len(), 1_000_001);
    }
}

mod values {
    use fastedit_core::table::*;

    fn num(s: &str) -> Decimal {
        Decimal::parse(s).unwrap_or_else(|| panic!("{s}"))
    }

    #[test]
    fn numbers_are_exact_or_text() {
        for (s, shown) in [("0", "0"), ("-12.50", "-12.50"), ("+3", "3"), (".5", "0.5"), ("-0.05", "-0.05"), ("1,234,567.8", "1234567.8"), ("(1,000)", "-1000"), (" 42 ", "42")] {
            assert_eq!(num(s).to_string(), shown);
        }
        for s in ["", "-", "007", "00.5", "1,23", "1234,567", ",123", "12,", "1.", "1e5", "0x1F", "1 000", "--1", "(-1)", "NaN", &"9".repeat(39)] {
            assert!(Decimal::parse(s).is_none(), "{s}");
        }
        assert!(num("9007199254740993") > num("9007199254740992"));
        assert!(num("-1.5") < num("-1.2") && num("-0.5") < num("0.5") && num("2") == num("2.00"));
        assert!(!num("999999999999999").is_long() && num("1000000000000000").is_long());
        let mut sum = Decimal::ZERO;
        for _ in 0..10 {
            sum = sum.checked_add(num("0.1")).unwrap();
        }
        assert_eq!(sum.to_string(), "1.0");
        assert!(num(&"9".repeat(38)).checked_add(num(&"9".repeat(38))).is_none());
        assert!(num(&"9".repeat(38)).checked_add(num("0.1")).is_none());
    }

    #[test]
    fn dates() {
        let d = |s| Date::parse(s).unwrap_or_else(|| panic!("{s}"));
        assert!(d("2024-02-29") == d("20240229") && d("2024/2/29") == d("113/02/29"));
        assert!(d("2024-01-01 00:00") == d("2024-01-01") && d("2024-01-01T00:00:00.001") > d("2024-01-01"));
        assert!(d("99/12/31".replace("99", "100").as_str()) < d("101/01/01"));
        for s in ["2023-02-29", "2024-13-01", "2024-1", "1/2/2024", "2024-01-01 24:00", "2024-01-01 1", "99/12/31", "12345678", "2024-01/01"] {
            assert!(Date::parse(s).is_none(), "{s}");
        }
        for (s, kind) in [("20240101", Kind::Date), ("12345678", Kind::Integer), ("007", Kind::Text), ("1234567890123456", Kind::Text), ("-1.5", Kind::Decimal), ("  ", Kind::Blank)] {
            assert_eq!(kind_of(s), kind, "{s}");
        }
    }
}

mod queries {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::Enc;
    use std::sync::atomic::AtomicBool;

    fn matching(t: &Table, f: Filter) -> Vec<u32> {
        with_job(|job| filter(t, Rows::Range(0..t.rows()), &f, job)).unwrap().unwrap().rows
    }
    fn key(column: usize, descending: bool) -> SortKey {
        SortKey { column, descending, as_text: false }
    }
    fn sorted(t: &Table, keys: &[SortKey]) -> Vec<u32> {
        with_job(|job| sort(t, Rows::Range(0..t.rows()), keys, 1 << 30, job)).unwrap().unwrap()
    }

    #[test]
    fn conditions() {
        let t = csv("apple,10,2024-01-31 23:00\nBanana,9,2024-02-01\ncherry,007,113/01/15\n  ,x,\n");
        let cell = |c, t| Filter::Cell(c, t);
        let s = |s: &str| s.to_string();
        for (f, rows) in [
            (cell(0, Test::Equals(s("apple"))), vec![0]),
            (cell(0, Test::NotEquals(s("apple"))), vec![1, 2, 3]),
            (cell(0, Test::Contains(s("an"))), vec![1]),
            (cell(0, Test::StartsWith(s("b"))), vec![]),
            (cell(0, Test::EndsWith(s("ry"))), vec![2]),
            (cell(0, Test::Blank), vec![3]),
            (cell(2, Test::NotBlank), vec![0, 1, 2]),
            (cell(1, Test::Greater(s("9"))), vec![0]),
            (cell(1, Test::Less(s("10"))), vec![1]),
            (cell(2, Test::Less(s("2024-02-01"))), vec![0, 2]),
            (cell(0, Test::Greater(s("b"))), vec![2]),
            (cell(2, Test::DateBetween(Some(s("2024-01-31")), Some(s("2024-01-31")))), vec![0]),
            (cell(2, Test::DateBetween(None, Some(s("2024-01-15")))), vec![2]),
            (cell(0, Test::Regex(s("(?i)^b"))), vec![1]),
            (cell(9, Test::Blank), vec![0, 1, 2, 3]),
            (Filter::All(vec![]), vec![0, 1, 2, 3]),
            (Filter::Any(vec![]), vec![]),
            (Filter::Any(vec![cell(0, Test::Equals(s("apple"))), Filter::All(vec![cell(1, Test::Equals(s("9"))), cell(0, Test::NotBlank)])]), vec![0, 1]),
            (Filter::All((0..6).map(|c| cell(c, Test::NotEquals(s("apple")))).collect()), vec![1, 2, 3]),
        ] {
            assert_eq!(matching(&t, f.clone()), rows, "{f:?}");
        }
        for bad in [Test::Regex(s("(a)\\1")), Test::Regex(s("a{1000}{1000}{1000}")), Test::DateBetween(Some(s("soon")), None)] {
            let e = with_job(|job| filter(&t, Rows::Range(0..4), &cell(0, bad), job)).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    #[test]
    fn mixed_values_have_one_order_and_blanks_come_last() {
        let t = csv("b\n10\n2024-01-01\n\n007\n-3\na\n9\n2023/5/5\n1234567890123456\n");
        assert_eq!(sorted(&t, &[key(0, false)]), [5, 7, 1, 8, 2, 4, 9, 6, 0, 3]);
        assert_eq!(sorted(&t, &[key(0, true)]), [0, 6, 9, 4, 2, 8, 1, 7, 5, 3]);
        let text = SortKey { column: 0, descending: false, as_text: true };
        assert_eq!(sorted(&t, &[text]), [5, 4, 1, 9, 8, 2, 7, 6, 0, 3]);
    }

    #[test]
    fn numbers_texts_and_nul_order_correctly() {
        let values = ["-100", "-12.5", "-12.45", "-1", "-0.001", "0", "0.00000000000000000001", "0.1", "0.11", "1", "1.5", "999999999999999"];
        let mut r = Random(5);
        let mut order: Vec<usize> = (0..values.len()).collect();
        for i in (1..order.len()).rev() {
            order.swap(i, r.below(i + 1));
        }
        let t = csv(&order.iter().map(|&i| format!("{}\n", values[i])).collect::<String>());
        let got: Vec<usize> = sorted(&t, &[key(0, false)]).iter().map(|&row| order[row as usize]).collect();
        assert_eq!(got, (0..values.len()).collect::<Vec<_>>());
        let got: Vec<usize> = sorted(&t, &[key(0, true)]).iter().map(|&row| order[row as usize]).collect();
        assert_eq!(got, (0..values.len()).rev().collect::<Vec<_>>());
        let t = csv("ab,1\na,1\na\0,1\na,0\n");
        assert_eq!(sorted(&t, &[key(0, false), key(1, false)]), [3, 1, 2, 0]);
        assert_eq!(sorted(&t, &[key(0, true), key(1, false)]), [0, 2, 3, 1]);
    }

    #[test]
    fn several_columns_stably_on_many_rows() {
        let mut r = Random(11);
        let data: Vec<(u32, String)> = (0..100_000).map(|_| (r.below(50) as u32, ["x", "y", "中"][r.below(3)].to_string())).collect();
        let t = csv(&data.iter().map(|(n, s)| format!("{n},{s}\n")).collect::<String>());
        let mut expected: Vec<u32> = (0..data.len() as u32).collect();
        expected.sort_by(|&a, &b| {
            let (a, b) = (&data[a as usize], &data[b as usize]);
            a.1.cmp(&b.1).then(b.0.cmp(&a.0))
        });
        assert_eq!(sorted(&t, &[key(1, false), key(0, true)]), expected);
        // Equal keys keep the order they were given in, not that of the file.
        let given: Vec<u32> = (0..1000).rev().collect();
        let got = with_job(|job| sort(&t, Rows::List(&given), &[], 1 << 20, job)).unwrap().unwrap();
        assert_eq!(got, given);
        let found = matching(&t, Filter::Cell(0, Test::Equals("7".into())));
        assert_eq!(found, (0..data.len() as u32).filter(|&i| data[i as usize].0 == 7).collect::<Vec<_>>());
    }

    #[test]
    fn big5_text_is_compared_as_text() {
        let t = build(&encode(Enc::Big5, "功能,1\n許可,2\n功,3\n"), Enc::Big5, ',', false, Limits::default());
        assert_eq!(matching(&t, Filter::Cell(0, Test::StartsWith("功".into()))), [0, 2]);
        // By code point.
        assert_eq!(sorted(&t, &[key(0, false)]), [2, 0, 1]);
    }

    #[test]
    fn memory_limits_long_rows_and_cancel() {
        let text = "a,1\n".repeat(20_000) + &format!("{},2\n", "z".repeat(100));
        let t = build(text.as_bytes(), Enc::Utf8, ',', false, Limits { max_row: 50, ..Limits::default() });
        let all = || Rows::Range(0..t.rows());
        with_job(|job| {
            let f = filter(&t, all(), &Filter::All(vec![]), job).unwrap().unwrap();
            assert_eq!((f.rows.len(), f.skipped), (20_000, 1));
            assert_eq!(sort(&t, all(), &[key(0, true)], 1 << 24, job).unwrap().unwrap()[20_000], 20_000);
            for too_little in [1000, 20_001 * 48 + 100] {
                let e = sort(&t, all(), &[key(0, false)], too_little, job).unwrap_err();
                assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory);
            }
        });
        let cancel = AtomicBool::new(true);
        let job = Job { threads: 2, cancel: &cancel, progress: &|_| {} };
        assert!(filter(&t, all(), &Filter::All(vec![]), &job).unwrap().is_none());
        assert!(sort(&t, all(), &[key(0, false)], 1 << 24, &job).unwrap().is_none());
    }

    #[test]
    fn cancel_during_a_filter_stops_it() {
        let t = csv(&"a\n".repeat(200_000));
        let cancel = AtomicBool::new(false);
        let progress = |_| cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let job = Job { threads: 2, cancel: &cancel, progress: &progress };
        assert!(filter(&t, Rows::Range(0..t.rows()), &Filter::All(vec![]), &job).unwrap().is_none());
    }
}

mod detection {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::Enc;

    #[test]
    fn guesses_delimiter_header_and_types() {
        let text = "帳號;戶名;金額;日期;備註\n0012345;甲,乙;1,200.50;2024-01-02;\n0099999;丙;-3;2024/1/3;x|y\n1234567890123456789;丁;0;20240104;z\n".repeat(1)
            + &"0000001;戊;5;2024-01-05;w\n".repeat(20);
        for enc in [Enc::Utf8, Enc::Big5, Enc::Utf16Le] {
            let s = snap(&encode(enc, &text), enc);
            let g = detect(&s).unwrap();
            assert_eq!((g.delimiter, g.header), (';', true), "{enc:?}");
            assert!(g.delimiter_confidence > 0.9 && g.header_confidence > 0.8);
            let t = build(&encode(enc, &text), enc, g.delimiter, g.header, Limits::default());
            let types: Vec<Kind> = column_types(&t).unwrap().iter().map(|c| c.kind).collect();
            assert_eq!(types, [Kind::Text, Kind::Text, Kind::Decimal, Kind::Date, Kind::Text]);
        }
        let guess = |s: &str| detect(&snap(s.as_bytes(), Enc::Utf8)).unwrap();
        assert_eq!(guess("1\t2\n3\t4\n").delimiter, '\t');
        assert!(!guess("1\t2\n3\t4\n").header);
        assert_eq!(guess("a|b\nc|d\n").delimiter, '|');
        let one = guess("just a line\nand another\n");
        assert_eq!((one.delimiter, one.delimiter_confidence), (',', 0.0));
        assert_eq!(guess("").delimiter, ',');
        // Nine in ten numbers make a number column, with less certainty.
        let t = csv(&("1\n".repeat(19) + "n/a\n"));
        assert_eq!(column_types(&t).unwrap(), [ColumnType { kind: Kind::Integer, confidence: 0.95 }]);
    }
}

mod statistics {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::Enc;
    use std::sync::atomic::AtomicBool;

    #[test]
    fn statistics() {
        let t = csv("\"1,000.25\",a\n(0.25),b\n-10,a\n007,a\nn/a,\n  ,c\n2024-01-01,c\n1234567890123456,a\n");
        let s = with_job(|job| column_stats(&t, Rows::Range(0..t.rows()), &[0, 1, 5], 1000, job)).unwrap().unwrap();
        let n = &s[0];
        assert_eq!((n.rows, n.blank, n.distinct, n.exact), (8, 1, 7, true));
        assert_eq!((n.numbers, n.long_numbers, n.non_numeric, n.overflow), (4, 1, 3, false));
        assert_eq!(n.sum.as_deref(), Some("1234567890124446.00"));
        let pair = |a: &str, b: &str| Some((a.to_string(), b.to_string()));
        assert_eq!(n.number_range, pair("-10", "1234567890123456"));
        assert_eq!(n.date_range, pair("2024-01-01", "2024-01-01"));
        assert_eq!(n.text_range, pair("007", "n/a"));
        assert_eq!(s[1].top, [("a".into(), 4), ("c".into(), 2), ("b".into(), 1)]);
        assert_eq!((s[2].rows, s[2].blank, s[2].distinct, s[2].sum.clone()), (8, 8, 0, None));
    }

    #[test]
    fn sums_on_many_rows_match_and_overflow_is_told() {
        let mut r = Random(3);
        let cents: Vec<i64> = (0..50_000).map(|_| r.below(2_000_000_000) as i64 - 1_000_000_000).collect();
        let text: String = cents.iter().map(|c| format!("{}{}.{:02}\n", if *c < 0 { "-" } else { "" }, c.abs() / 100, c.abs() % 100)).collect();
        let t = csv(&text);
        let s = with_job(|job| column_stats(&t, Rows::Range(0..t.rows()), &[0], 100, job)).unwrap().unwrap().remove(0);
        let total: i64 = cents.iter().sum();
        assert_eq!(s.sum, Some(format!("{}{}.{:02}", if total < 0 { "-" } else { "" }, total.abs() / 100, total.abs() % 100)));
        // Too many to tell apart: a lower bound, and said to be one.
        assert!(!s.exact && s.distinct >= 100 && s.distinct < 50_000);
        let t = csv(&format!("{0}\n{0}\n", "9".repeat(38)));
        let s = with_job(|job| column_stats(&t, Rows::Range(0..2), &[0], 100, job)).unwrap().unwrap().remove(0);
        assert!(s.overflow && s.sum.is_none() && s.numbers == 2);
    }

    #[test]
    fn duplicate_keys() {
        let t = csv("001,a,x\n1,a,y\n001,\"a\",z\nb,c,\n1,a,w\n001a,,\n001,a\n");
        let d = with_job(|job| duplicates(&t, Rows::Range(0..t.rows()), &[0, 1], 1 << 20, job)).unwrap().unwrap();
        assert_eq!(d.groups, [vec![0, 2, 6], vec![1, 4]]);
        let order = [4, 6, 1, 0];
        let d = with_job(|job| duplicates(&t, Rows::List(&order), &[0, 1], 1 << 20, job)).unwrap().unwrap();
        assert_eq!(d.groups, [vec![4, 1], vec![6, 0]]);
    }

    #[test]
    fn long_rows_memory_limits_and_cancel() {
        let text = "a,1\n".repeat(20_000) + &format!("{},2\n", "z".repeat(100));
        let t = build(text.as_bytes(), Enc::Utf8, ',', false, Limits { max_row: 50, ..Limits::default() });
        let all = || Rows::Range(0..t.rows());
        with_job(|job| {
            assert_eq!(column_stats(&t, all(), &[1], 10, job).unwrap().unwrap()[0].skipped, 1);
            assert_eq!(duplicates(&t, all(), &[0], 1 << 24, job).unwrap().unwrap().skipped, 1);
            let e = duplicates(&t, all(), &[0], 1000, job).unwrap_err();
            assert_eq!(e.kind(), std::io::ErrorKind::OutOfMemory);
        });
        let cancel = AtomicBool::new(true);
        let job = Job { threads: 2, cancel: &cancel, progress: &|_| {} };
        assert!(column_stats(&t, all(), &[0], 10, &job).unwrap().is_none());
        assert!(duplicates(&t, all(), &[0], 1 << 24, &job).unwrap().is_none());
    }
}

mod output {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::Enc;

    fn written(t: &Table, rows: Rows, options: &Export) -> (Vec<u8>, Exported) {
        let mut out = Vec::new();
        let done = with_job(|job| export(t, rows, options, &mut out, job)).unwrap().unwrap();
        (out, done)
    }
    const PLAIN: Export = Export { cols: None, header: None, delimiter: ',', guard_formulas: false, bom: false };

    #[test]
    fn chosen_rows_and_columns_as_written() {
        let t = build(b"id,name,amount\n007,\"a,b\",1.50\n008,c\"d,2\n009\n", Enc::Utf8, ',', true, Limits::default());
        let header = t.header_cells(Some(&[2, 0])).unwrap();
        let options = Export { cols: Some(&[2, 0]), header: header.as_ref(), ..PLAIN };
        let (out, done) = written(&t, Rows::List(&[1, 0, 2]), &options);
        assert_eq!(out, b"amount,id\r\n2,008\r\n1.50,007\r\n,009\r\n");
        assert_eq!(done, Exported { rows: 3, guarded: 0 });
        // Quotes only where needed; an uneven row stays uneven.
        let (out, _) = written(&t, Rows::Range(0..3), &PLAIN);
        assert_eq!(out, b"007,\"a,b\",1.50\r\n008,\"c\"\"d\",2\r\n009\r\n");
        let (out, _) = written(&t, Rows::Range(0..1), &Export { delimiter: '\t', bom: true, ..PLAIN });
        assert_eq!(out, b"\xEF\xBB\xBF007\ta,b\t1.50\r\n");
    }

    #[test]
    fn a_mark_in_the_text_is_not_taken_for_a_byte_order_mark() {
        let t = build("\u{FEFF}\u{FEFF}x,y\n".as_bytes(), Enc::Utf8, ',', false, Limits::default());
        let (out, _) = written(&t, Rows::Range(0..1), &PLAIN);
        assert_eq!(out, "\"\u{FEFF}x\",y\r\n".as_bytes());
    }

    #[test]
    fn formulas_are_guarded_and_counted() {
        let cells = ["=1+1", "+886", "-2+3", "-", "@x", "\tx", "\rx", "-12", "-1,234.50", "-007", "a=b", " =1", ""];
        let text = cells.map(|c| format!("\"{c}\"")).join(",") + "\n";
        for enc in [Enc::Utf8, Enc::Utf16Le] {
            let t = build(&encode(enc, &text), enc, ',', false, Limits::default());
            let (out, done) = written(&t, Rows::Range(0..1), &Export { guard_formulas: true, ..PLAIN });
            let expected = "'=1+1,'+886,'-2+3,'-,'@x,'\tx,\"'\rx\",-12,\"-1,234.50\",-007,a=b, =1,\r\n";
            assert_eq!(out, encode(enc, expected), "{enc:?}");
            assert_eq!(done.guarded, 7);
        }
    }

    #[test]
    fn random_tables_survive_writing_and_reading() {
        let mut r = Random(42);
        let pieces = ["a", "0", ",", "\t", "|", ";", "\"", "\r", "\n", " ", "功", "許", "育", "中", "=", "¦"];
        for round in 0..400 {
            let enc = [Enc::Utf8, Enc::Big5, Enc::Utf16Le, Enc::Utf16Be, Enc::Gb18030][round % 5];
            let delimiters: &[char] = if matches!(enc, Enc::Big5) { &[',', '|', '\t', ';'] } else { &[',', '|', '\t', '¦'] };
            let columns = 1 + r.below(5);
            let cells: Vec<Vec<String>> = (0..1 + r.below(8))
                .map(|_| {
                    (0..columns)
                        .map(|_| (0..r.below(6)).map(|_| pieces[r.below(pieces.len() - (enc == Enc::Big5) as usize)]).collect())
                        .collect()
                })
                .collect();
            // Written by hand with every field quoted, then twice through `export`.
            let (from, to) = (delimiters[r.below(4)], delimiters[r.below(4)]);
            let quoted: String = cells
                .iter()
                .map(|row| row.iter().map(|c| format!("\"{}\"", c.replace('"', "\"\""))).collect::<Vec<_>>().join(&from.to_string()) + "\n")
                .collect();
            let t = build(&encode(enc, &quoted), enc, from, false, Limits::default());
            assert_eq!(all(&t), cells, "{enc:?} {from:?}");
            let (out, _) = written(&t, Rows::Range(0..t.rows()), &Export { delimiter: to, ..PLAIN });
            let back = build(&out, enc, to, false, Limits { chunk: 16, ..Limits::default() });
            assert_eq!(all(&back), cells, "{enc:?} {from:?} {to:?}");
            assert_eq!(back.flagged_rows(), 0);
        }
    }

    #[test]
    fn bytes_are_not_reinterpreted() {
        // Invalid in every sense, and still copied as it was.
        let bytes = b"\x81,\xFF\xFE,ok\n";
        for enc in [Enc::Utf8, Enc::Big5] {
            let t = build(bytes, enc, ';', false, Limits::default());
            let (out, _) = written(&t, Rows::Range(0..1), &Export { delimiter: ';', ..PLAIN });
            assert_eq!(out, b"\x81,\xFF\xFE,ok\r\n");
        }
    }

    #[test]
    fn a_row_too_long_to_read_stops_the_export() {
        let t = build(b"a\nbbbbbbbbbbbb\n", Enc::Utf8, ',', false, Limits { max_row: 5, ..Limits::default() });
        let e = with_job(|job| export(&t, Rows::Range(0..2), &PLAIN, &mut Vec::new(), job)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
        let e = with_job(|job| export(&t, Rows::Range(0..1), &Export { delimiter: '"', ..PLAIN }, &mut Vec::new(), job));
        assert_eq!(e.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }

    #[test]
    fn a_failing_destination_is_reported() {
        struct Full;
        impl std::io::Write for Full {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::StorageFull.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let t = csv(&"abcdefgh\n".repeat(20_000));
        let e = with_job(|job| export(&t, Rows::Range(0..t.rows()), &PLAIN, &mut Full, job)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::StorageFull);
    }

    #[test]
    fn sql_lists_in_batches() {
        let t = build(&encode(Enc::Big5, "001\nO'Brien\n\n功能\n-5\n"), Enc::Big5, ',', false, Limits::default());
        let mut out = Vec::new();
        let done = with_job(|job| sql_lists(&t, Rows::Range(0..5), 0, "NULL", 2, &mut out, job)).unwrap().unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "('001','O''Brien')\n(NULL,'功能')\n('-5')\n");
        assert_eq!(done, SqlLists { values: 5, batches: 3 });
        let mut out = Vec::new();
        with_job(|job| sql_lists(&t, Rows::Range(0..0), 0, "NULL", 1000, &mut out, job)).unwrap().unwrap();
        assert!(out.is_empty());
        let bad = build(b"\xFF\n", Enc::Utf8, ',', false, Limits::default());
        let e = with_job(|job| sql_lists(&bad, Rows::Range(0..1), 0, "NULL", 10, &mut Vec::new(), job)).unwrap_err();
        assert_eq!(e.kind(), std::io::ErrorKind::InvalidData);
    }
}

mod hostile {
    use super::common::*;
    use fastedit_core::table::*;
    use fastedit_core::Enc;

    #[test]
    fn damaged_text_does_not_panic() {
        let alphabet = [0x00, 0x0A, 0x0D, 0x22, 0x27, 0x2C, 0x2D, 0x3D, 0x7C, 0x81, 0x40, 0xA4, 0xD8, 0xDC, 0xE4, 0xFE, 0xFF, 0x30, 0x61];
        let mut r = Random(99);
        for round in 0..1500 {
            let bytes: Vec<u8> = (0..r.below(200)).map(|_| alphabet[r.below(alphabet.len())]).collect();
            let enc = Enc::ALL[round % 5];
            let delimiter = [',', '|', '功'][round / 5 % 3];
            let limits = Limits { chunk: 16 + r.below(16), max_quoted: 1 + r.below(40), ..Limits::default() };
            let t = build(&bytes, enc, delimiter, round % 2 == 0, limits);
            let n = t.rows();
            with_job(|job| {
                let f = Filter::Cell(0, Test::Contains("a".into()));
                filter(&t, Rows::Range(0..n), &f, job).unwrap().unwrap();
                let keys = [SortKey { column: 0, descending: true, as_text: false }];
                sort(&t, Rows::Range(0..n), &keys, 1 << 20, job).unwrap().unwrap();
                column_stats(&t, Rows::Range(0..n), &[0, 1], 10, job).unwrap().unwrap();
                duplicates(&t, Rows::Range(0..n), &[0], 1 << 20, job).unwrap().unwrap();
                let header = t.header_cells(None).unwrap();
                let options = Export { cols: None, header: header.as_ref(), delimiter: ';', guard_formulas: true, bom: false };
                export(&t, Rows::Range(0..n), &options, &mut Vec::new(), job).unwrap().unwrap();
                let _ = sql_lists(&t, Rows::Range(0..n), 0, "NULL", 3, &mut Vec::new(), job);
            });
            detect(&snap(&bytes, enc)).unwrap();
        }
    }
}
