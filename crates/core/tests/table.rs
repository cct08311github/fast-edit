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
