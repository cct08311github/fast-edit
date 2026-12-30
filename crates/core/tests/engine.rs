mod support;
#[path = "support/iterations.rs"]
mod iterations;
use support::TempFile;
use fastedit_core::source::{open_shared, PAGE};
use fastedit_core::{search::Query, Access, Document, EditKind, Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if n == 0 { 0 } else { (self.0 >> 11) % n }
    }
}
const B: Access = Access::Block;
fn no() -> AtomicBool {
    AtomicBool::new(false)
}
fn all(s: &Snapshot) -> Vec<u8> {
    let mut v = vec![];
    s.read_into(0, s.len(), &mut v).unwrap();
    v
}
fn words(enc: Enc) -> [&'static str; 11] {
    match enc {
        Enc::ShiftJis => ["日本", "番号", "abc", " ", "=", "完了", "ERROR", "あいう", "12", "，", "一"],
        Enc::EucKr => ["한국", "번호", "abc", " ", "=", "완료", "ERROR", "가나다", "12", ",", "한"],
        Enc::Windows1252 => ["déjà", "prix", "abc", " ", "=", "terminé", "ERROR", "éñç", "12", ",", "à"],
        _ => ["交易", "編號", "abc", " ", "=", "處理完成", "ERROR", "許功蓋", "12", "，", "一"],
    }
}
/// Text with newlines, CJK, astral characters and a few very long lines.
fn sample(enc: Enc, r: &mut Rng, target: usize) -> Vec<u8> {
    let words = words(enc);
    let mut s = String::new();
    while s.len() < target {
        let n = if r.below(40) == 0 { 6000 } else { r.below(20) };
        for _ in 0..n {
            s += words[r.below(words.len() as u64) as usize];
        }
        if (!enc.is_legacy() || enc == Enc::Gb18030) && r.below(9) == 0 {
            s.push('😀');
        }
        s += if r.below(3) == 0 { "\r\n" } else { "\n" };
    }
    enc.encode(&s).unwrap()
}
fn paged(name: &str, data: &[u8]) -> (TempFile, Arc<Source>) {
    let p = TempFile::new(name, data);
    let s = Source::from_file(&p, open_shared(&p).unwrap(), data.len() as u64, Arc::new(|| {}));
    (p, s)
}
fn check(s: &Snapshot, m: &[u8], r: &mut Rng) {
    assert_eq!(all(s), m);
    let e = s.enc;
    // These fixtures keep LF as the line delimiter. Build the reference
    // offsets independently of both the codec and the page index.
    let lf: &[u8] = match e {
        Enc::Utf16Le => b"\n\0",
        Enc::Utf16Be => b"\0\n",
        _ => b"\n",
    };
    let ends: Vec<_> = m.chunks_exact(lf.len()).enumerate()
        .filter_map(|(i, b)| (b == lf).then_some(((i + 1) * lf.len()) as u64)).collect();
    assert_eq!(s.newlines(), Some(ends.len() as u64));
    assert_eq!(s.line_start(0, B), Some(0));
    assert_eq!(s.line_of(m.len() as u64, B), Some(ends.len() as u64));
    assert_eq!(s.line_start(ends.len() as u64 + 1, B), None);
    for _ in 0..8 {
        let u = e.unit() as u64;
        let at = r.below(m.len() as u64 / u + 1) * u;
        assert_eq!(s.line_of(at, B), Some(ends.partition_point(|&p| p <= at) as u64));
        let n = r.below(ends.len() as u64 + 2);
        let want = if n == 0 { Some(0) } else { ends.get(n as usize - 1).copied() };
        assert_eq!(s.line_start(n, B), want);
    }
}

/// Counts the lines an edit left unknown, as the window does in the background.
fn resolve(doc: &mut Document) {
    let now = doc.snapshot().clone();
    let resolved = now.resolve(&no()).unwrap();
    assert!(doc.counted(&now, resolved));
}

fn random_edits(enc: Enc, edits: u64, seed: u64) {
    let mut r = Rng(seed);
    let mut m = sample(enc, &mut r, 3 * PAGE + 777);
    let (_path, src) = paged(&format!("{enc:?}-{seed}"), &m);
    // The index arrives in the middle, as it does with a real big file.
    let mut doc = Document::new(Snapshot::from_source(src.clone(), enc));
    let mut history: Vec<Vec<u8>> = vec![];
    let u = enc.unit() as u64;
    // Even a short run needs an edit on both sides of indexing.
    let edits = edits.max(2);
    let index_at = 50.min(edits - 1);
    let mut checked_indexed_edit = false;
    let mut checked_after_index = false;
    let mut checked_undo = false;
    for i in 0..edits {
        if i == index_at {
            assert!(src.build_index(enc, 3, &no(), &|_| {}));
            assert_eq!(all(doc.snapshot()), m);
            resolve(&mut doc);
        }
        let len = m.len() as u64 / u;
        let a = r.below(len + 1) * u;
        let b = (a + if r.below(50) == 0 { r.below(3000) } else { r.below(6) } * u).min(len * u);
        let text = match r.below(4) {
            0 => vec![],
            1 => enc.encode("\n").unwrap(),
            2 => enc.encode(match enc { Enc::ShiftJis => "あa", Enc::EucKr => "가a", _ => "許a" }).unwrap(),
            _ => {
                let row = if enc == Enc::EucKr { "한x\n" } else { "字x\n" };
                enc.encode(&row.repeat(r.below(9) as usize)).unwrap()
            }
        };
        // Keep the model's size steady.
        let text = if m.len() > 5 * PAGE { vec![] } else { text };
        // The original's line mode is unknown during these first edits.
        // Check that LF waits without changing history, then make the
        // same-size CR edit so that both sides of indexing are exercised.
        let text = if i < index_at && enc.after_nth_newline(&text, 1).is_some() {
            let before = (doc.revision(), doc.history_bytes());
            let failure = doc.try_edit(a, b, &text, a, EditKind::Single).unwrap_err();
            assert_eq!(failure.kind(), std::io::ErrorKind::WouldBlock);
            assert_eq!((doc.revision(), doc.history_bytes()), before);
            let (lf, cr) = (enc.encode("\n").unwrap(), enc.encode("\r").unwrap());
            let mut early = text;
            for c in early.chunks_exact_mut(enc.unit()) {
                if c == lf.as_slice() {
                    c.copy_from_slice(&cr);
                }
            }
            early
        } else { text };
        // Add one complete group just after the index arrives, including
        // short UTF-16BE runs. Keep all original 5,000-edit checkpoints.
        let extra = index_at >= 20 && (index_at..index_at + 20).contains(&i);
        let phase = if extra { i - index_at } else { i % 5000 };
        if phase < 20 {
            history.push(m.clone());
        }
        let before = (i == index_at).then(|| m.clone());
        doc.edit(a, b, &text, a, EditKind::Single);
        m.splice(a as usize..b as usize, text);
        if let Some(before) = before {
            assert_eq!(all(doc.snapshot()), m);
            resolve(&mut doc);
            check(doc.snapshot(), &m, &mut Rng(seed));
            doc.undo(0).unwrap();
            assert_eq!(all(doc.snapshot()), before);
            doc.redo(0).unwrap();
            assert_eq!(all(doc.snapshot()), m);
            checked_indexed_edit = true;
        }
        if (1..20).contains(&phase) && i > index_at {
            // Before counting, which the content must not depend on.
            assert_eq!(all(doc.snapshot()), m);
            resolve(&mut doc);
            if extra {
                check(doc.snapshot(), &m, &mut Rng(seed + i));
            } else {
                check(doc.snapshot(), &m, &mut r);
            }
            checked_after_index = true;
        }
        if phase == 19 {
            checked_undo |= i >= index_at + 19 && history.len() == 20;
            let now = m.clone();
            for h in history.iter().rev() {
                doc.undo(0).unwrap();
                assert_eq!(&all(doc.snapshot()), h);
            }
            for expected in history.iter().skip(1).chain([&now]) {
                doc.redo(0).unwrap();
                assert_eq!(&all(doc.snapshot()), expected);
            }
            assert_eq!(all(doc.snapshot()), now);
            history.clear();
        }
    }
    assert!(checked_indexed_edit);
    if edits >= index_at + 20 {
        assert!(checked_after_index && checked_undo);
    }
    assert_eq!(all(doc.snapshot()), m);
    resolve(&mut doc);
    check(doc.snapshot(), &m, &mut r);
}

fn edits() -> u64 {
    iterations::get("FASTEDIT_EDITS", 6_000)
}

#[test]
fn only_an_absent_iteration_count_uses_the_default() {
    use std::env::VarError;
    assert_eq!(iterations::parse(Err(VarError::NotPresent), 123), Some(123));
    assert_eq!(iterations::parse(Err(VarError::NotUnicode("bad".into())), 123), None);
    for value in ["", "0", "000", "1 ", "3.5", "many", "-1", "18446744073709551616"] {
        assert_eq!(iterations::parse(Ok(value.into()), 123), None);
    }
    assert_eq!(iterations::parse(Ok("300000".into()), 123), Some(300000));
}

#[test]
fn random_edits_shift_jis_and_euc_kr() {
    random_edits(Enc::ShiftJis, edits(), 6);
    random_edits(Enc::EucKr, edits(), 7);
}
#[test]
fn random_edits_utf8() {
    random_edits(Enc::Utf8, edits(), 1);
}
#[test]
fn random_edits_big5() {
    random_edits(Enc::Big5, edits(), 2);
}
#[test]
fn random_edits_gb18030() {
    random_edits(Enc::Gb18030, edits(), 3);
}
#[test]
fn random_edits_utf16() {
    random_edits(Enc::Utf16Le, edits(), 4);
    random_edits(Enc::Utf16Be, edits() / 4, 5);
}

#[test]
fn rows_agree_in_both_directions() {
    for enc in Enc::ALL.into_iter().chain([Enc::ShiftJis, Enc::EucKr, Enc::Windows1252]) {
        for seed in 1..4 {
            let mut r = Rng(seed * 77);
            let mut m = sample(enc, &mut r, 300_000);
            if seed == 3 {
                // One line, no newline and no ASCII at all.
                let words = words(enc);
                m = enc.encode(&[words[7], words[10]].concat().repeat(20_000)).unwrap();
            }
            let s = Snapshot::from_source(Source::from_bytes(m.clone(), enc), enc);
            let mut rows = vec![0];
            while let Some(n) = s.next_row(*rows.last().unwrap(), B).unwrap() {
                assert!(n > *rows.last().unwrap());
                rows.push(n);
            }
            for w in rows.windows(2) {
                assert!(w[1] - w[0] <= 3 * 4096);
                assert_eq!(s.prev_row(w[1], B), Some(Some(w[0])));
                assert!(!enc.decode(&m[w[0] as usize..w[1] as usize]).text.contains(&0xFFFD));
            }
            for _ in 0..3000 {
                let u = enc.unit() as u64;
                let p = r.below(s.len() / u + 1) * u;
                let want = rows[rows.partition_point(|&x| x <= p) - 1];
                assert_eq!(s.row_start(p, B), Some(want), "{enc:?} {p}");
            }
            // Every line start is a row.
            for n in 0..s.newlines().unwrap() {
                assert!(rows.binary_search(&s.line_start(n, B).unwrap()).is_ok());
            }
        }
    }
}

#[test]
fn editing_a_long_record_keeps_distant_words_on_the_same_rows() {
    let bytes = (0..4000).map(|n| format!(" {n:08},欄位{x:06} ", x = n * 13)).collect::<String>().into_bytes();
    let mut doc = Document::new(Snapshot::from_source(Source::from_bytes(bytes.clone(), Enc::Utf8), Enc::Utf8));
    let starts = |s: &Snapshot| {
        let mut rows = vec![0];
        while let Some(next) = s.next_row(*rows.last().unwrap(), B).unwrap() {
            assert!(next > *rows.last().unwrap());
            assert!(std::str::from_utf8(&s.read(*rows.last().unwrap(), next, B).unwrap()).is_ok());
            assert_eq!(s.prev_row(next, B), Some(rows.last().copied()));
            rows.push(next);
        }
        rows
    };
    let before = starts(doc.snapshot());
    for input in ["x", "文", "🦀"] {
        doc.edit(1, 1, input.as_bytes(), 1, EditKind::Single);
        let after = starts(doc.snapshot());
        let retained = before.windows(2).zip(after.windows(2))
            .filter(|(a, b)| a.iter().zip(*b).all(|(&x, &y)| x + input.len() as u64 == y))
            .count();
        assert!(retained * 5 > before.len() * 4, "only {retained} stable rows out of {}", before.len());
        let mut expected = bytes.clone();
        expected.splice(1..1, input.bytes());
        assert_eq!(all(doc.snapshot()), expected);
        doc.undo(0).unwrap();
        assert_eq!(all(doc.snapshot()), bytes);
        assert_eq!(starts(doc.snapshot()), before);
    }
}

#[test]
fn row_lookup_matches_walking_past_utf8_words_breaks_and_invalid_bytes() {
    use fastedit_core::rows::CUT;
    let size = CUT as usize;
    for ending in [b"".as_slice(), b"\n", b"\r", b"\r\n"] {
        for len in [size * 4 - 1, size * 4, size * 4 + 1] {
            let mut bytes = vec![b'a'; len];
            bytes[2 * size - 1..][..ending.len()].copy_from_slice(ending);
            for k in 1..=4 {
                let pos = size * k - if k % 2 == 0 { 512 } else { 32 };
                bytes[pos..pos + 5].copy_from_slice(b" x\xff\x80y");
            }
            let s = Snapshot::from_source(Source::from_bytes(bytes.clone(), Enc::Utf8), Enc::Utf8);
            assert_eq!(s.next_row(0, B), Some(Some(CUT - 31)));
            let mut start = 0;
            let mut rebuilt = vec![];
            loop {
                let next = s.next_row(start, B).unwrap();
                let end = next.unwrap_or(s.len() + 1);
                assert!(start < end);
                for p in start..end {
                    assert_eq!(s.row_start(p, B), Some(start), "{ending:?} len {len} pos {p}");
                }
                rebuilt.extend(s.read(start, end.min(s.len()), B).unwrap());
                let Some(n) = next else { break };
                assert_eq!(s.prev_row(n, B), Some(Some(start)));
                start = n;
            }
            assert_eq!(bytes, rebuilt);
        }
    }
    let repeated = b" xxxxxxxxxxxxxxx".repeat(400);
    let s = Snapshot::from_source(Source::from_bytes(repeated, Enc::Utf8), Enc::Utf8);
    assert_eq!(s.next_row(0, B), Some(Some(CUT)));
}

#[test]
fn search_matches_a_simple_scan() {
    let mut r = Rng(9);
    for enc in Enc::ALL.into_iter().chain([Enc::ShiftJis, Enc::EucKr, Enc::Windows1252]) {
        let m = sample(enc, &mut r, 9_000_000);
        let (_path, src) = paged(&format!("s{enc:?}"), &m);
        let s = Snapshot::from_source(src, enc);
        let text = String::from_utf16(&enc.decode(&m).text).unwrap();
        let words = words(enc);
        let middle = words[7].chars().nth(1).unwrap().to_string();
        let suffix = format!("{}a", words[10]);
        for (q, case) in [(words[5], true), ("error", false), ("ERROR", true), ("error", true), (&middle, true), ("2\n", true), (&suffix, false)] {
            let hay = if case { text.clone() } else { text.to_ascii_lowercase() };
            let want = hay.matches(q).count() as u64;
            let query = Query::new(q, enc, case).unwrap();
            assert_eq!(query.count(&s, 4, &no()).unwrap(), Some(want), "{enc:?} {q}");
        }
        let pattern = format!("{}ab", words[7].chars().last().unwrap());
        let q = Query::new(&pattern, enc, true).unwrap();
        let (mut at, mut fwd) = (0, vec![]);
        while let Some(i) = q.next(&s, at, &no()).unwrap() {
            fwd.push(i);
            at = i + q.len();
        }
        let (mut at, mut back) = (s.len(), vec![]);
        while let Some(i) = q.prev(&s, at, &no()).unwrap() {
            back.push(i);
            at = i;
            if back.len() > 50 { break; }
        }
        assert!(fwd.len() > 100);
        assert!(back.iter().eq(fwd.iter().rev().take(51)));
    }
}

/// 0x5C is the trail byte of 功 and 許 in Big5: a byte search would find it there.
#[test]
fn big5_trail_bytes_are_not_matches() {
    let m = Enc::Big5.encode("許功蓋\\許功蓋").unwrap();
    let s = Snapshot::from_source(Source::from_bytes(m.clone(), Enc::Big5), Enc::Big5);
    let q = Query::new("\\", Enc::Big5, true).unwrap();
    assert_eq!(q.count(&s, 1, &no()).unwrap(), Some(1));
    assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(6));
}

#[test]
fn undecodable_bytes_survive() {
    let m: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
    for enc in [Enc::Utf8, Enc::Big5, Enc::Gb18030, Enc::Utf16Le] {
        let mut d = Document::new(Snapshot::from_source(Source::from_bytes(m.clone(), enc), enc));
        d.edit(100, 100, b"xy", 100, EditKind::Typing);
        d.edit(100, 102, b"", 102, EditKind::Deleting);
        assert_eq!(all(d.snapshot()), m);
        let dec = enc.decode(&m);
        assert_eq!(dec.offsets.len(), dec.text.len() + 1);
    }
}

#[test]
fn history_spans_follow_grouped_typing_deletion_and_replacement() {
    let src = Source::from_bytes(b"abcdef".to_vec(), Enc::Utf8);
    let mut d = Document::new(Snapshot::from_source(src, Enc::Utf8));
    assert_eq!(d.history_span(true), None);
    d.edit(2, 2, b"1", 2, EditKind::Typing);
    assert!(d.continues_group(3, 3, EditKind::Typing));
    d.edit(3, 3, b"23", 3, EditKind::Typing);
    assert!(!d.continues_group(3, 5, EditKind::Deleting));
    d.edit(3, 5, b"", 5, EditKind::Deleting);
    assert!(d.continues_group(2, 3, EditKind::Deleting));
    d.edit(2, 3, b"", 3, EditKind::Deleting);
    assert!(d.continues_group(2, 3, EditKind::Deleting));
    d.edit(2, 3, b"", 2, EditKind::Deleting);
    assert!(!d.continues_group(0, 2, EditKind::Single));
    d.edit(0, 2, b"xyz", 2, EditKind::Single);
    let edits = [(2, 2, 5), (2, 6, 2), (0, 2, 3)];
    assert_eq!(all(d.snapshot()), b"xyzdef");
    assert_eq!(d.history_span(false), None);
    for (start, before, after) in edits.into_iter().rev() {
        assert_eq!(d.history_span(true), Some((start, after, before)));
        let (id, target) = d.history_target(true).unwrap();
        let target = all(target);
        d.undo(0).unwrap();
        assert_eq!(d.revision(), id);
        assert_eq!(all(d.snapshot()), target);
    }
    assert_eq!(all(d.snapshot()), b"abcdef");
    for span in edits {
        assert_eq!(d.history_span(false), Some(span));
        let (id, target) = d.history_target(false).unwrap();
        let target = all(target);
        d.redo(0).unwrap();
        assert_eq!(d.revision(), id);
        assert_eq!(all(d.snapshot()), target);
    }
    assert_eq!(all(d.snapshot()), b"xyzdef");
}

#[test]
fn typing_is_one_undo_step_and_dirty_tracks_saves() {
    let mut d = Document::new(Snapshot::from_source(Source::from_bytes(vec![], Enc::Utf8), Enc::Utf8));
    for (i, c) in "hello".bytes().enumerate() {
        d.edit(i as u64, i as u64, &[c], i as u64, EditKind::Typing);
    }
    assert!(d.dirty());
    assert_eq!(d.undo(5), Some(0));
    assert!(d.snapshot().is_empty() && !d.dirty());
    assert_eq!(d.redo(0), Some(5));
    d.saved(d.revision());
    assert!(!d.dirty());
    d.edit(5, 5, b"!", 5, EditKind::Typing);
    assert!(d.dirty());
    d.undo(6);
    assert!(!d.dirty());
    assert_eq!(all(d.snapshot()), b"hello");
}

#[test]
fn encodings_are_detected() {
    use fastedit_core::encoding::detect;
    let t = "本系統於今日完成交易處理，請確認結果。\r\n第二行 log=1\r\n";
    assert_eq!(detect(t.as_bytes()), Some(Enc::Utf8));
    assert_eq!(detect(&t.as_bytes()[..10]), Some(Enc::Utf8));
    assert_eq!(detect(&Enc::Big5.encode(t).unwrap()), Some(Enc::Big5));
    let s = "本系统于今日完成交易处理，请确认结果。\r\n第二行\r\n";
    assert_eq!(detect(&Enc::Gb18030.encode(s).unwrap()), Some(Enc::Gb18030));
    assert_eq!(detect(b"plain ascii\r\n"), None);
    assert_eq!(detect(&Enc::Utf16Le.encode("abc,def\r\n一二三\r\n").unwrap()), Some(Enc::Utf16Le));
    assert_eq!(detect(&Enc::Utf16Be.encode(t).unwrap()), Some(Enc::Utf16Be));
}

#[test]
fn late_non_utf8_text_is_noticed() {
    let mut m = b"plain ascii line\n".repeat(400_000);
    let (_path, src) = paged("ascii", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    assert_eq!(src.not_utf8(), None);
    let at = m.len() as u64;
    m.extend(Enc::Big5.encode("第一筆交易處理完成\n").unwrap());
    let (_path2, src) = paged("late", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    let bad = src.not_utf8().unwrap();
    assert!(bad >= at && bad < m.len() as u64);
    m.truncate(at as usize);
    m.extend("第一筆交易處理完成\n".repeat(200_000).as_bytes());
    let (_path3, src) = paged("utf8", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    assert_eq!(src.not_utf8(), None);
}

/// A big file as it is edited: indexed, with nothing cached.
fn indexed(name: &str, pages: usize) -> (TempFile, Arc<Source>, Vec<u8>) {
    let m = b"0123456789 line\n".repeat(pages * PAGE / 16);
    let (path, src) = paged(name, &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    (path, src, m)
}

/// Edits far apart, so that the second one splits a piece whose start is not cached.
fn two_distant_edits(doc: &mut Document, src: &Source, m: &mut Vec<u8>) {
    let (first, second) = (10 * PAGE + PAGE / 2, 30 * PAGE + PAGE / 2);
    doc.edit(first as u64, first as u64, b"\n", 0, EditKind::Single);
    m.insert(first, b'\n');
    src.drop_pages();
    assert!(doc.snapshot().read(second as u64, second as u64 + 1, B).is_some());
    doc.edit(second as u64, second as u64, b"\n", 0, EditKind::Single);
    m.insert(second, b'\n');
}

#[test]
fn an_edit_never_reads_a_missing_page_and_the_lines_are_counted_later() {
    let (_path, src, mut m) = indexed("lazy-lines", 40);
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    two_distant_edits(&mut doc, &src, &mut m);
    assert_eq!(all(doc.snapshot()), m);
    // Only a read on this thread could have supplied the count.
    assert_eq!(doc.snapshot().newlines(), None);
    let now = doc.snapshot().clone();
    assert_eq!(now.resolve(&AtomicBool::new(true)).err().map(|e| e.kind()), Some(std::io::ErrorKind::Interrupted));
    let resolved = now.resolve(&no()).unwrap();
    let before = (doc.revision(), doc.dirty(), doc.history_bytes());
    assert!(doc.counted(&now, resolved));
    assert_eq!(before, (doc.revision(), doc.dirty(), doc.history_bytes()));
    check(doc.snapshot(), &m, &mut Rng(9));
    assert!(doc.undo(0).is_some() && doc.undo(0).is_some() && doc.undo(0).is_none());
}

#[test]
fn a_failed_read_is_reported_and_the_count_can_be_tried_again() {
    let (path, src, mut m) = indexed("lost-lines", 40);
    let original = m.clone();
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    doc.edit(0, 0, b"", 0, EditKind::Single);
    src.drop_pages();
    std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(PAGE as u64).unwrap();
    let at = 30 * PAGE + 7;
    doc.edit(at as u64, at as u64, b"\n", 0, EditKind::Single);
    m.insert(at, b'\n');
    assert_eq!(doc.snapshot().newlines(), None);
    assert!(doc.snapshot().resolve(&no()).is_err());
    std::fs::write(&path, &original).unwrap();
    resolve(&mut doc);
    assert_eq!(doc.snapshot().newlines(), Some(Enc::Utf8.count_newlines(&m)));
}

#[test]
fn counting_that_an_edit_overtook_is_dropped() {
    let (_path, src, mut m) = indexed("overtaken-lines", 40);
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    two_distant_edits(&mut doc, &src, &mut m);
    let old = doc.snapshot().clone();
    let resolved = old.resolve(&no()).unwrap();
    doc.edit(1, 1, b"x", 1, EditKind::Typing);
    m.insert(1, b'x');
    assert!(!doc.counted(&old, resolved));
    assert_eq!(all(doc.snapshot()), m);
    // Counting between two keys does not split their undo step.
    let undone = all(&old);
    resolve(&mut doc);
    doc.edit(2, 2, b"y", 2, EditKind::Typing);
    m.insert(2, b'y');
    resolve(&mut doc);
    check(doc.snapshot(), &m, &mut Rng(11));
    assert_eq!(doc.undo(3), Some(1));
    assert_eq!(all(doc.snapshot()), undone);
}

#[test]
fn undo_and_redo_do_not_read_the_file() {
    let m = b"0123456789 line\n".repeat(40 * PAGE / 16);
    let (_path, src) = paged("undo-lines", &m);
    // Typed before the index was there, so both revisions have unknown counts.
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    let at = (20 * PAGE + 7) as u64;
    doc.edit(at, at, b"x", at, EditKind::Single);
    let other = (30 * PAGE + 7) as u64;
    doc.edit(other, other, b"x", at, EditKind::Single);
    assert_eq!(doc.snapshot().len(), m.len() as u64 + 2);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    src.drop_pages();
    for _ in 0..2 {
        assert!(doc.undo(0).is_some());
        assert_eq!((doc.snapshot().newlines(), src.cached_bytes()), (None, 0));
    }
    assert!(!doc.dirty());
    for _ in 0..2 {
        assert!(doc.redo(0).is_some());
        assert_eq!((doc.snapshot().newlines(), src.cached_bytes()), (None, 0));
    }
}

#[test]
fn ambiguous_rows_wait_for_the_character_index_then_retry_the_same_position() {
    use fastedit_core::rows::CUT;
    for enc in [Enc::Big5, Enc::Gb18030, Enc::ShiftJis, Enc::EucKr] {
        let mut data = vec![0x81; 16 * CUT as usize];
        data[0] = b'x';
        let (_file, src) = paged("pending-rows", &data);
        let s = Snapshot::from_source(src.clone(), enc);
        let at = 9 * CUT + 5;
        assert_eq!(s.row_start(at, B), None, "{enc:?}");
        assert_eq!(s.next_row(9 * CUT + 1, B), None, "{enc:?}");
        assert!(src.build_index(enc, 2, &no(), &|_| {}));
        assert_eq!(s.row_start(at, B), Some(9 * CUT + 1), "{enc:?}");
        assert_eq!(s.next_row(9 * CUT + 1, B), Some(Some(10 * CUT + 1)), "{enc:?}");
    }
}

/// Fixture mistakes must fail loudly in both debug and release tests.
#[test]
fn a_range_that_cannot_be_changes_nothing() {
    let mut doc = Document::new(Snapshot::from_source(Source::from_bytes(b"abc".to_vec(), Enc::Utf8), Enc::Utf8));
    for (start, end) in [(2, 1), (0, 4), (4, 4), (u64::MAX, u64::MAX)] {
        let preflight = doc.check_edit(start, end, b"x").unwrap_err();
        assert_eq!(preflight.kind(), std::io::ErrorKind::InvalidInput);
        let error = doc.try_edit(start, end, b"x", 0, EditKind::Single).unwrap_err();
        assert_eq!(error.to_string(), preflight.to_string());
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| doc.edit(start, end, b"x", 0, EditKind::Single)));
        assert!(stopped.is_err());
        assert_eq!((all(doc.snapshot()), doc.dirty(), doc.has_history()), (b"abc".to_vec(), false, false));
    }
}

#[test]
fn reading_past_the_end_reserves_only_what_there_is() {
    let s = Snapshot::from_source(Source::from_bytes(b"abc".to_vec(), Enc::Utf8), Enc::Utf8);
    assert_eq!(s.read(1, u64::MAX, B), Some(b"bc".to_vec()));
    assert_eq!(s.read(u64::MAX, u64::MAX, B), Some(vec![]));
}

#[test]
fn a_missing_page_never_blocks_the_ui() {
    let m = vec![b'a'; 3 * PAGE];
    let (_path, src) = paged("ui", &m);
    let s = Snapshot::from_source(src, Enc::Utf8);
    let t = std::time::Instant::now();
    assert!(s.read(10, 20, Access::Cached).is_none());
    while s.read(10, 20, Access::Cached).is_none() {
        assert!(t.elapsed().as_secs() < 5);
        std::thread::yield_now();
    }
    assert!(t.elapsed().as_secs() < 5);
    assert_eq!(s.read(10, 20, Access::Cached).unwrap(), m[10..20]);
}

#[test]
fn line_counts_wait_for_the_original_cr_mode_even_after_splits_and_merges() {
    for enc in Enc::ALL {
        let bytes = |s: &str| enc.encode(s).unwrap();
        let u = enc.unit() as u64;
        let (_file, src) = paged("cr-mode", &bytes("a\rb\rc"));
        let mut doc = Document::new(Snapshot::from_source(src.clone(), enc));
        doc.edit(u, u, &bytes("x\ry"), u, EditKind::Single);
        doc.edit(2 * u, 2 * u, &bytes("Z"), u, EditKind::Single);
        assert!(src.build_index(enc, 2, &no(), &|_| {}));
        resolve(&mut doc);
        let verify = |s: &Snapshot, text: &str| {
            let data = bytes(text);
            assert_eq!(all(s), data);
            assert!(s.cr_only());
            assert_eq!(s.newlines(), Some(3));
            for (i, b) in text.bytes().enumerate() {
                let at = (i as u64 + 1) * u;
                let n = text[..=i].matches('\r').count() as u64;
                assert_eq!(s.line_of(at, B), Some(n));
                if b == b'\r' {
                    assert_eq!(s.line_start(n, B), Some(at));
                }
            }
        };
        verify(doc.snapshot(), "axZ\ry\rb\rc");
        doc.edit(5 * u, 5 * u, &bytes("!"), 0, EditKind::Typing);
        verify(doc.snapshot(), "axZ\ry!\rb\rc");
        assert!(doc.undo(0).is_some());
        verify(doc.snapshot(), "axZ\ry\rb\rc");
    }
}

#[test]
fn legacy_encodings_have_no_signature_even_before_indexing() {
    for enc in [Enc::Big5, Enc::Gb18030, Enc::ShiftJis, Enc::EucKr, Enc::Windows1252] {
        let (_file, src) = paged("legacy-head", b"\xef\xbb\xbfabc");
        let snap = Snapshot::from_source(src.clone(), enc);
        assert_eq!(snap.signature(), Some(0));
        assert!(src.index().is_none() && src.cached_bytes() == 0);
        assert!(src.build_index(enc, 1, &no(), &|_| {}));
        assert_eq!(snap.signature(), Some(0));
    }
}

#[test]
fn replacing_every_byte_before_indexing_keeps_the_newlines_pending() {
    let (_file, src) = paged("pending-cr", b"a\rb");
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    doc.edit(0, 3, b"c\rd\re", 0, EditKind::Single);
    assert_eq!(doc.snapshot().newlines(), None);
    let pending = doc.snapshot().resolve(&no()).err().unwrap();
    assert_eq!(pending.kind(), std::io::ErrorKind::WouldBlock);
    assert_eq!(pending.to_string(), "尚未完成換行索引");
    let cancelled = doc.snapshot().resolve(&AtomicBool::new(true)).err().unwrap();
    assert_eq!(cancelled.kind(), std::io::ErrorKind::Interrupted);
    assert!(src.build_index(Enc::Utf8, 1, &no(), &|_| {}));
    resolve(&mut doc);
    assert_eq!(doc.snapshot().newlines(), Some(2));
    assert_eq!(doc.snapshot().line_start(2, B), Some(4));
}

#[test]
fn an_empty_file_rejects_old_counts_and_batches_in_a_different_encoding() {
    let src = Source::from_bytes(Vec::new(), Enc::Utf8);
    let old = Snapshot::from_source(src.clone(), Enc::Utf8);
    let current = Snapshot::from_source(src, Enc::Utf16Le);
    let insert = fastedit_core::batch::Change { start: 0, end: 0, text: "a" };
    let batch = old.prepare(&[insert], &no()).unwrap();
    let mut doc = Document::new(current.clone());
    assert!(doc.apply(batch, 0).is_err());
    assert!(!doc.counted(&old, old.clone()));
    assert!(!doc.counted(&current, old.clone()));
    assert!(!old.same_as(&current));
    assert_eq!(doc.snapshot().enc, Enc::Utf16Le);
}

#[test]
fn counting_zero_bytes_of_a_file_piece_needs_no_page() {
    let m = b"0123456789 line\n".repeat(2 * PAGE / 16);
    let file = TempFile::new("piece-start", &m);
    let on_page = Arc::new(|| {});
    let src = Source::from_file(&file, open_shared(&file).unwrap(), m.len() as u64, on_page.clone());
    let idle = Arc::strong_count(&on_page);
    let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
    // Split before indexing so the edit cannot queue a read that outlives drop_pages.
    doc.edit(0, 37, b"", 0, EditKind::Single);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    assert_eq!(doc.snapshot().newlines(), None);
    resolve(&mut doc);
    assert_eq!(doc.snapshot().newlines(), Some(Enc::Utf8.count_newlines(&m[37..])));
    src.drop_pages();
    assert_eq!(src.cached_bytes(), 0);
    assert_eq!(doc.snapshot().line_of(0, Access::Cached), Some(0));
    // An unfinished request still holds the callback, even before it fills the cache.
    assert_eq!(Arc::strong_count(&on_page), idle);
    assert_eq!(src.read_failures(), 0);
    assert_eq!(src.cached_bytes(), 0);
}

#[test]
fn nonoverlapping_search_carries_a_match_across_a_worker_boundary() {
    const STEP: usize = 4 << 20;
    for (pattern, text, exact) in [
        ("aa", "aaa", true), ("aa", "aaaaaaaaaaaaa", true), ("aba", "ababa", true),
        ("aA", "AaA", false), ("ab", "ababa", true),
    ] {
        let q = Query::new(pattern, Enc::Utf8, exact).unwrap();
        let left = STEP + 1 - pattern.len();
        let mut data = vec![b'-'; STEP + (64 << 10)];
        data[left..left + text.len()].copy_from_slice(text.as_bytes());
        let s = Snapshot::from_source(Source::from_bytes(data, Enc::Utf8), Enc::Utf8);
        let mut fwd = Vec::new();
        let mut at = 0;
        while let Some(hit) = q.next(&s, at, &no()).unwrap() {
            fwd.push(hit);
            at = hit + q.len();
        }
        let expected: Vec<u64> = text.to_ascii_lowercase().match_indices(&pattern.to_ascii_lowercase())
            .map(|(i, _)| (left + i) as u64).collect();
        assert_eq!(fwd, expected);
        let mut rev = Vec::new();
        at = s.len();
        while let Some(hit) = q.prev(&s, at, &no()).unwrap() {
            rev.push(hit);
            at = hit;
        }
        let counts = [1, 4].map(|n| q.count(&s, n, &no()).unwrap().unwrap());
        assert_eq!((rev, counts), (expected.into_iter().rev().collect(), [fwd.len() as u64; 2]), "{pattern}");
    }
}

#[test]
fn a_run_of_overlapping_matches_can_span_more_than_one_region() {
    let len = (9 << 20) + 7;
    let mut data = vec![b'A'; len];
    data[0] = b'-';
    let q = Query::new("AAA", Enc::Utf8, true).unwrap();
    let s = Snapshot::from_source(Source::from_bytes(data, Enc::Utf8), Enc::Utf8);
    let n = (s.len() - 1) / 3;
    for threads in [1, 2, 4] {
        assert_eq!(q.count(&s, threads, &no()).unwrap(), Some(n));
    }
    for before in [s.len(), s.len() - 1, 1 + 3 * (n - 1), (4 << 20) + 1] {
        let expected = 1 + ((before - 2) / 3).min(n - 1) * 3;
        assert_eq!(q.prev(&s, before, &no()).unwrap(), Some(expected), "{before}");
    }
    let cancelled = AtomicBool::new(true);
    assert_eq!(q.count(&s, 4, &cancelled).unwrap(), None);
    assert_eq!(q.prev(&s, s.len(), &cancelled).unwrap(), None);
}

#[test]
fn very_long_folded_text_is_literal_and_keeps_character_boundaries() {
    let pattern = "a".repeat(256 * 1024);
    let q = Query::new(&pattern, Enc::Utf8, false).unwrap();
    let hay = format!("_{}_", pattern.to_uppercase());
    let s = Snapshot::from_source(Source::from_bytes(hay.into_bytes(), Enc::Utf8), Enc::Utf8);
    assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(1));
    assert_eq!(q.prev(&s, s.len(), &no()).unwrap(), Some(1));
    assert_eq!(q.count(&s, 3, &no()).unwrap(), Some(1));
    for enc in [Enc::Utf16Le, Enc::Utf16Be, Enc::Big5] {
        let pair = if enc == Enc::Big5 {
            // 0xA4 0x41 and 0xA4 0x61 differ in their trail, not an ASCII letter.
            let from = |trail| String::from_utf16(&enc.decode(&[0xa4, trail]).text).unwrap();
            (from(b'A'), from(b'a'))
        } else {
            ("\u{4100}".into(), "\u{6100}".into())
        };
        let pattern = format!("{}{}", "a".repeat(6000), pair.0);
        let q = Query::new(&pattern, enc, false).unwrap();
        let prefix = format!("{}{}-", "A".repeat(6000), pair.1);
        let data = enc.encode(&format!("{prefix}{}", pattern.to_ascii_uppercase())).unwrap();
        let expected = enc.encode(&prefix).unwrap().len() as u64;
        let s = Snapshot::from_source(Source::from_bytes(data, enc), enc);
        assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(expected), "{enc:?}");
        assert_eq!(q.prev(&s, s.len(), &no()).unwrap(), Some(expected), "{enc:?}");
        assert_eq!(q.count(&s, 4, &no()).unwrap(), Some(1));
    }
}

#[test]
fn long_multibyte_matches_cross_a_worker_boundary_before_a_truncated_tail() {
    const STEP: usize = 4 << 20;
    for (enc, ch, pair) in [
        (Enc::Big5, '中', [0xa4, 0xa4]),
        (Enc::Gb18030, '中', [0xd6, 0xd0]),
        (Enc::ShiftJis, 'あ', [0x82, 0xa0]),
        (Enc::EucKr, '가', [0xb0, 0xa1]),
    ] {
        let pattern = format!("{}a", ch.to_string().repeat(2050));
        let needle = Query::new(&pattern, enc, false).unwrap();
        assert_eq!(needle.len(), 4101);
        let mut data = vec![b'-'; STEP - 1];
        // First character split over both a 256 KiB page and a 4 MiB worker boundary.
        let first = data.len() as u64;
        data.extend(pair.repeat(2050));
        data.extend(b"A-");
        let second = data.len() as u64;
        data.extend(pair.repeat(2050));
        data.extend([b'a', pair[0]]);
        let (_path, src) = paged("split-long-query", &data);
        let s = Snapshot::from_source(src.clone(), enc);
        let verify = |snap: &Snapshot| {
            assert_eq!(needle.next(snap, 0, &no()).unwrap(), Some(first));
            assert_eq!(needle.next(snap, first + 1, &no()).unwrap(), Some(second));
            assert_eq!(needle.next(snap, second + 1, &no()).unwrap(), None);
            assert_eq!(needle.prev(snap, snap.len(), &no()).unwrap(), Some(second));
            assert_eq!(needle.prev(snap, second, &no()).unwrap(), Some(first));
            for threads in [1, 4] {
                assert_eq!(needle.count(snap, threads, &no()).unwrap(), Some(2));
            }
            assert_eq!(all(snap), data);
        };
        verify(&s);
        src.drop_pages();
        assert!(src.build_index(enc, 3, &no(), &|_| {}));
        verify(&s);
        let mut doc = Document::new(s);
        doc.edit(first, second, b"!", first, EditKind::Single);
        assert_eq!(needle.count(doc.snapshot(), 3, &no()).unwrap(), Some(1));
        assert_eq!(doc.undo(0), Some(first));
        src.drop_pages();
        verify(doc.snapshot());
    }
}

#[test]
fn ambiguous_multibyte_search_agrees_before_and_after_indexing() {
    let enc = Enc::Big5;
    let mut data = vec![0xa4; (8 << 20) + 1];
    data[0] = b'!';
    data.push(b'a');
    let (_path, src) = paged("unindexed-search", &data);
    let q = Query::new(&format!("{}A", "中".repeat(3000)), enc, false).unwrap();
    let s = Snapshot::from_source(src.clone(), enc);
    for indexed in [false, true] {
        if indexed {
            assert!(src.build_index(enc, 2, &no(), &|_| {}));
        }
        assert_eq!(q.count(&s, 4, &no()).unwrap(), Some(1));
        assert_eq!(q.next(&s, 4 << 20, &no()).unwrap(), Some(s.len() - q.len()));
        assert_eq!(q.prev(&s, s.len(), &no()).unwrap(), Some(s.len() - q.len()));
    }
}

#[test]
fn temporary_test_files_are_distinct_and_clean_up_on_unwind() {
    let first = TempFile::new("owners", b"first");
    let mut second = None;
    let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let owned = TempFile::new("owners", b"second");
        second = Some(owned.to_path_buf());
        let _read = open_shared(&owned).unwrap();
        panic!("simulated assertion failure");
    }));
    assert!(stopped.is_err());
    assert!(!second.unwrap().exists());
    assert_eq!(std::fs::read(&first).unwrap(), b"first");
}

#[test]
fn a_single_bad_byte_in_long_utf8_text_does_not_change_the_guess_to_a_legacy_codec() {
    use fastedit_core::encoding::detect;
    let text = "編輯記錄的第一項操作，請記住原始檔案。\n".repeat(40);
    for at in [0, 1, text.len() / 2, text.len() / 2 + 2, text.len()] {
        let mut data = text.as_bytes().to_vec();
        data.insert(at, 0xff);
        assert_eq!(detect(&data), Some(Enc::Utf8), "byte {at}");
    }
    assert_ne!(detect(b"OK\xff"), Some(Enc::Utf8));
    // Several valid UTF-8 sequences, then one invalid UTF-8 byte, can
    // still be valid legacy text. The original decoder must win.
    for (codec, tail) in [(encoding_rs::BIG5, &b"\xa4A"[..]), (encoding_rs::GB18030, &b"\x80"[..])] {
        let mut data = b"\xc2\xa1".repeat(100);
        data.extend_from_slice(tail);
        assert!(!codec.decode_without_bom_handling(&data).1);
        assert_ne!(detect(&data), Some(Enc::Utf8));
    }
    for (enc, text) in [
        (Enc::Big5, "本系統於今日完成交易處理，請確認結果。"),
        (Enc::Gb18030, "本系统于今日完成交易处理，请确认结果。"),
    ] {
        let data = enc.encode(&text.repeat(25)).unwrap();
        for end in [data.len() - 1, data.len()] {
            assert_eq!(detect(&data[..end]), Some(enc));
        }
    }
}

#[test]
fn a_row_cut_at_a_real_break_never_adds_an_empty_row() {
    use fastedit_core::rows::CUT;
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Big5, Enc::Gb18030] {
        let u = enc.unit() as u64;
        for eol in ["\n", "\r", "\r\n"] {
            for len in [CUT - u, CUT, CUT + u, 2 * CUT - u, 2 * CUT, 2 * CUT + u] {
                let text = "a".repeat((len / u) as usize) + eol + eol + "b";
                let snap = Snapshot::from_source(Source::from_bytes(enc.encode(&text).unwrap(), enc), enc);
                let next = len + eol.len() as u64 * u;
                let last = next + eol.len() as u64 * u;
                let mut rows = vec![0];
                rows.extend((CUT..len).step_by(CUT as usize));
                rows.extend([next, last]);
                for (i, &row) in rows.iter().enumerate() {
                    let msg = (enc, eol, len, row);
                    assert_eq!(snap.row_start(row, B), Some(row), "{msg:?}");
                    assert_eq!(snap.next_row(row, B), Some(rows.get(i + 1).copied()), "{msg:?}");
                    let prev = i.checked_sub(1).map(|j| rows[j]);
                    assert_eq!(snap.prev_row(row, B), Some(prev), "{msg:?}");
                }
                assert_eq!(snap.row_start(len, B), Some(rows[rows.len() - 3]));
            }
        }
    }
}

#[test]
fn single_letter_case_folding_still_skips_legacy_trail_bytes() {
    for enc in [Enc::Big5, Enc::Gb18030, Enc::ShiftJis, Enc::EucKr] {
        let lead = (0x81..=0xfe).find(|&b| enc.char_len(&[b, b'A']) == (2, true)).unwrap();
        let data = vec![lead, b'A', b'a', b'A', lead, b'A'];
        let snap = Snapshot::from_source(Source::from_bytes(data, enc), enc);
        for letter in ["a", "A"] {
            let q = Query::new(letter, enc, false).unwrap();
            assert_eq!(q.next(&snap, 0, &no()).unwrap(), Some(2));
            assert_eq!(q.prev(&snap, snap.len(), &no()).unwrap(), Some(3));
            assert_eq!(q.count(&snap, 2, &no()).unwrap(), Some(2));
        }
    }
}
