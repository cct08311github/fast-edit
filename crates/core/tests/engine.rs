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
/// Text with newlines, CJK, astral characters and a few very long lines.
fn sample(enc: Enc, r: &mut Rng, target: usize) -> Vec<u8> {
    let words = ["交易", "編號", "abc", " ", "=", "處理完成", "ERROR", "許功蓋", "12", "，", "一"];
    let mut s = String::new();
    while s.len() < target {
        let n = if r.below(40) == 0 { 6000 } else { r.below(20) };
        for _ in 0..n {
            s += words[r.below(words.len() as u64) as usize];
        }
        if enc != Enc::Big5 && r.below(9) == 0 {
            s.push('😀');
        }
        s += if r.below(3) == 0 { "\r\n" } else { "\n" };
    }
    enc.encode(&s).unwrap()
}
fn paged(name: &str, data: &[u8]) -> (std::path::PathBuf, Arc<Source>) {
    let p = std::env::temp_dir().join(format!("fastedit-{}-{name}", std::process::id()));
    std::fs::write(&p, data).unwrap();
    let s = Source::from_file(&p, open_shared(&p).unwrap(), data.len() as u64, Arc::new(|| {}));
    (p, s)
}
fn check(s: &Snapshot, m: &[u8], r: &mut Rng) {
    assert_eq!(all(s), m);
    let e = s.enc;
    assert_eq!(s.newlines(), Some(e.count_newlines(m)));
    for _ in 0..8 {
        let u = e.unit() as u64;
        let at = r.below(m.len() as u64 / u + 1) * u;
        assert_eq!(s.line_of(at, B), Some(e.count_newlines(&m[..at as usize])));
        let n = r.below(e.count_newlines(m) + 2);
        let want = if n == 0 { Some(0) } else { e.after_nth_newline(m, n).map(|i| i as u64) };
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
    let (path, src) = paged(&format!("{enc:?}-{seed}"), &m);
    // The index arrives in the middle, as it does with a real big file.
    let mut doc = Document::new(Snapshot::from_source(src.clone(), enc));
    let mut history: Vec<Vec<u8>> = vec![];
    let u = enc.unit() as u64;
    for i in 0..edits {
        if i == 50 {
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
            2 => enc.encode("許a").unwrap(),
            _ => enc.encode(&"字x\n".repeat(r.below(9) as usize)).unwrap(),
        };
        // Keep the model's size steady.
        let text = if m.len() > 5 * PAGE { vec![] } else { text };
        if i % 5000 < 20 {
            history.push(m.clone());
        }
        doc.edit(a, b, &text, a, EditKind::Single);
        m.splice(a as usize..b as usize, text);
        if i % 5000 < 20 && i % 5000 > 0 && i > 50 {
            // Before counting, which the content must not depend on.
            assert_eq!(all(doc.snapshot()), m);
            resolve(&mut doc);
            check(doc.snapshot(), &m, &mut r);
        }
        if i % 5000 == 19 {
            let now = m.clone();
            for h in history.iter().rev() {
                doc.undo(0).unwrap();
                assert_eq!(&all(doc.snapshot()), h);
            }
            for _ in 0..history.len() {
                doc.redo(0).unwrap();
            }
            assert_eq!(all(doc.snapshot()), now);
            history.clear();
        }
    }
    assert_eq!(all(doc.snapshot()), m);
    resolve(&mut doc);
    check(doc.snapshot(), &m, &mut r);
    let _ = std::fs::remove_file(path);
}

fn edits() -> u64 {
    std::env::var("FASTEDIT_EDITS").ok().and_then(|v| v.parse().ok()).unwrap_or(6_000)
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
    for enc in Enc::ALL {
        for seed in 1..4 {
            let mut r = Rng(seed * 77);
            let mut m = sample(enc, &mut r, 300_000);
            if seed == 3 {
                // One line, no newline and no ASCII at all.
                m = enc.encode(&"許功蓋一".repeat(20_000)).unwrap();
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
    for enc in Enc::ALL {
        let m = sample(enc, &mut r, 9_000_000);
        let (path, src) = paged(&format!("s{enc:?}"), &m);
        let s = Snapshot::from_source(src, enc);
        let text = String::from_utf16(&enc.decode(&m).text).unwrap();
        for (q, case) in [("處理完成", true), ("error", false), ("ERROR", true), ("error", true), ("功", true), ("2\n", true), ("一a", false)] {
            let hay = if case { text.clone() } else { text.to_ascii_lowercase() };
            let want = hay.matches(q).count() as u64;
            let query = Query::new(q, enc, case).unwrap();
            assert_eq!(query.count(&s, 4, &no()).unwrap(), Some(want), "{enc:?} {q}");
        }
        let q = Query::new("蓋ab", enc, true).unwrap();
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
        let _ = std::fs::remove_file(path);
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
    let (path, src) = paged("ascii", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    assert_eq!(src.not_utf8(), None);
    let at = m.len() as u64;
    m.extend(Enc::Big5.encode("第一筆交易處理完成\n").unwrap());
    let (path2, src) = paged("late", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    let bad = src.not_utf8().unwrap();
    assert!(bad >= at && bad < m.len() as u64);
    m.truncate(at as usize);
    m.extend("第一筆交易處理完成\n".repeat(200_000).as_bytes());
    let (path3, src) = paged("utf8", &m);
    assert!(src.build_index(Enc::Utf8, 2, &no(), &|_| {}));
    assert_eq!(src.not_utf8(), None);
    for p in [path, path2, path3] {
        let _ = std::fs::remove_file(p);
    }
}

/// A big file as it is edited: indexed, with nothing cached.
fn indexed(name: &str, pages: usize) -> (std::path::PathBuf, Arc<Source>, Vec<u8>) {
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
    let (path, src, mut m) = indexed("lazy-lines", 40);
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
    let _ = std::fs::remove_file(path);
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
    let _ = std::fs::remove_file(path);
}

#[test]
fn counting_that_an_edit_overtook_is_dropped() {
    let (path, src, mut m) = indexed("overtaken-lines", 40);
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
    let _ = std::fs::remove_file(path);
}

#[test]
fn undo_and_redo_do_not_read_the_file() {
    let m = b"0123456789 line\n".repeat(40 * PAGE / 16);
    let (path, src) = paged("undo-lines", &m);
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
    let _ = std::fs::remove_file(path);
}

/// A debug build stops at the mistake; a release build ignores it.
#[test]
fn a_range_that_cannot_be_changes_nothing() {
    let mut doc = Document::new(Snapshot::from_source(Source::from_bytes(b"abc".to_vec(), Enc::Utf8), Enc::Utf8));
    for (start, end) in [(2, 1), (0, 4), (4, 4), (u64::MAX, u64::MAX)] {
        let stopped = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| doc.edit(start, end, b"x", 0, EditKind::Single)));
        assert_eq!(stopped.is_err(), cfg!(debug_assertions));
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
    let (path, src) = paged("ui", &m);
    let s = Snapshot::from_source(src, Enc::Utf8);
    assert!(s.read(10, 20, Access::Cached).is_none());
    let t = std::time::Instant::now();
    while s.read(10, 20, Access::Cached).is_none() {
        assert!(t.elapsed().as_secs() < 5);
        std::thread::yield_now();
    }
    let _ = std::fs::remove_file(path);
}
