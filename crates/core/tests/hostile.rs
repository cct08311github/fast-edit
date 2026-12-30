//! Malformed and changing files must never crash, hang or alter bytes.
mod support;
#[path = "support/iterations.rs"]
mod iterations;
#[path = "support/deadline.rs"]
mod deadline;
use fastedit_core::backup;
use fastedit_core::convert::{convert, Eol, Target};
use fastedit_core::encoding::detect;
use fastedit_core::source::open_shared;
use fastedit_core::{search::Query, Access, Document, EditKind, Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::{Duration, Instant};

const B: Access = Access::Block;
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if n == 0 { 0 } else { (self.0 >> 11) % n }
    }
}
/// Bytes that sit on the edges of every encoding, or pure noise.
fn garbage(r: &mut Rng, len: usize) -> Vec<u8> {
    const EDGE: [u8; 22] = [
        0, 9, 10, 13, 0x30, 0x39, 0x40, 0x5C, 0x7F, 0x80, 0x81, 0xA1, 0xBF, 0xC0, 0xD8, 0xDC, 0xDF, 0xE0, 0xED, 0xF4, 0xFE, 0xFF,
    ];
    let edge = r.below(3) > 0;
    let lines = r.below(2) == 0;
    (0..len)
        .map(|_| match r.below(256) as u8 {
            b if !edge => b,
            b if !lines && b % 22 == 2 => 0x81,
            b => EDGE[b as usize % 22],
        })
        .collect()
}
fn rounds(n: u64) -> u64 {
    iterations::get("FASTEDIT_ROUNDS", n)
}

#[test]
fn garbage_in_every_encoding() {
    let mut r = Rng(0x1234_5678_9ABC_DEF1);
    // Keep the original byte corpus stable when adding manual encodings.
    let mut extra = Rng(0xABC1_2345_6789_DEF1);
    let no = AtomicBool::new(false);
    for round in 0..rounds(600) {
        let len = [0, 1, 2, 3, 7, 300, 5000, 13000][r.below(8) as usize] as usize;
        let b = garbage(&mut r, len);
        detect(&b);
        for enc in Enc::ALL.into_iter().chain(Enc::EXTRA) {
            let r = if Enc::ALL.contains(&enc) { &mut r } else { &mut extra };
            let d = enc.decode(&b);
            assert_eq!(d.text.len() + 1, d.offsets.len(), "{enc:?} round {round}");
            assert!(d.offsets.windows(2).all(|w| w[0] <= w[1]) && *d.offsets.last().unwrap() as usize == len);
            let s = Snapshot::from_source(Source::from_bytes(b.clone(), enc), enc);
            // Rows cover the file exactly once, going down and going up.
            let (mut at, mut down) = (0, vec![0]);
            while let Some(n) = s.next_row(at, B).unwrap() {
                assert!(n > at && n <= len as u64);
                down.push(n);
                at = n;
            }
            let mut up = vec![at];
            while let Some(p) = s.prev_row(at, B).unwrap() {
                assert!(p < at);
                up.push(p);
                at = p;
            }
            up.reverse();
            assert_eq!(down, up, "{enc:?} round {round} len {len}");
            for _ in 0..4 {
                let p = r.below(len as u64 + 1);
                let start = s.row_start(p, B).unwrap();
                let expected = down[down.partition_point(|&row| row <= p) - 1];
                assert_eq!(start, expected, "{enc:?} round {round} pos {p}");
            }
            for text in ["a", "\u{4E00}", "\\", "\n", "許功"] {
                let Ok(q) = Query::new(text, enc, false) else { continue };
                let mut from = 0;
                let mut n = 0;
                let mut ascii = d.text.iter().zip(&d.offsets).filter_map(|(&c, &offset)| {
                    (c == u16::from(b'a') || c == u16::from(b'A')).then_some(u64::from(offset))
                });
                while let Some(h) = q.next(&s, from, &no).unwrap() {
                    assert!(h >= from && h + q.len() <= len as u64);
                    if text == "a" {
                        assert_eq!(Some(h), ascii.next(), "{enc:?} round {round}");
                    }
                    from = h + q.len().max(1);
                    n += 1;
                }
                if text == "a" {
                    assert_eq!(ascii.next(), None, "{enc:?} round {round}");
                }
                assert_eq!(q.count(&s, 3, &no).unwrap(), Some(n), "{enc:?} {text:?} round {round}");
            }
            // Editing keeps every other byte as it was.
            let mut doc = Document::new(s);
            let u = enc.unit() as u64;
            let p = r.below(len as u64 / u + 1) * u;
            let new = enc.encode("x").unwrap();
            doc.edit(p, p, &new, p, EditKind::Single);
            let mut out = vec![];
            doc.snapshot().read_into(0, doc.snapshot().len(), &mut out).unwrap();
            let want = [&b[..p as usize], &new, &b[p as usize..]].concat();
            assert_eq!(out, want);
        }
    }
}

#[test]
fn a_file_cut_short_while_open() {
    deadline::within(Duration::from_secs(20), read_after_truncation);
}

fn read_after_truncation() {
    let data = "一行文字 line\r\n".repeat(200_000);
    let p = support::TempFile::new("cut", data.as_bytes());
    let src = Source::from_file(&p, open_shared(&p).unwrap(), data.len() as u64, Arc::new(|| {}));
    let s = Snapshot::from_source(src.clone(), Enc::Utf8);
    assert!(s.next_row(0, B).unwrap().is_some());
    let f = std::fs::OpenOptions::new().write(true).open(&p).unwrap();
    f.set_len(100).unwrap();
    drop(f);
    let end = s.len();
    let t = Instant::now();
    let mut out = vec![];
    // Saving from a file that lost its content must fail, not write a shorter file.
    assert!(s.read_into(0, end, &mut out).is_err());
    let no = AtomicBool::new(false);
    for cached in [true, false] {
        if !cached {
            src.drop_pages();
        }
        assert_eq!(src.cached_bytes() != 0, cached);
        let target = Target::Newlines(Eol::Lf);
        let error = convert(&s, target, [0; 3], &mut std::io::sink(), &no).err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
        let error = backup::write(std::io::sink(), &s, None).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::UnexpectedEof);
    }
    assert!(Query::new("沒有", Enc::Utf8, true).unwrap().next(&s, 0, &no).is_err());
    assert!(!src.build_index(Enc::Utf8, 4, &no, &|_| {}));
    assert!(src.load_all(&no).is_err());
    for _ in 0..50 {
        // The window never blocks, and never gets made-up content.
        let _ = s.row_start(end, Access::Cached);
        let _ = s.line_of(end, Access::Cached);
        std::thread::sleep(Duration::from_millis(2));
    }
    assert!(s.read(end - 100, end, Access::Cached).is_none());
    assert!(t.elapsed() < Duration::from_secs(20));
}

#[test]
fn hostile_queries_are_plain_text() {
    deadline::within(Duration::from_secs(10), check_literal_queries);
}

fn check_literal_queries() {
    let no = AtomicBool::new(false);
    let text = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa!".repeat(20_000);
    let s = Snapshot::from_source(Source::from_bytes(text.into_bytes(), Enc::Utf8), Enc::Utf8);
    let t = Instant::now();
    for q in ["(a+)+$", "(a|a)*b", "[", "\\", "a{1000000}", "(?i)", "^", "\0"] {
        assert_eq!(Query::new(q, Enc::Utf8, false).unwrap().next(&s, 0, &no).unwrap(), None, "{q}");
    }
    let long = "啊".repeat(1_000);
    assert_eq!(Query::new(&long, Enc::Utf8, false).unwrap().next(&s, 0, &no).unwrap(), None);
    assert!(t.elapsed() < Duration::from_secs(10));
}

/// Positions from before an edit must be harmless afterwards.
#[test]
fn stale_positions() {
    let mut r = Rng(77);
    let automatic = Enc::ALL.into_iter().cycle().take(40 * Enc::ALL.len());
    let manual = Enc::EXTRA.into_iter().cycle().take(40 * Enc::EXTRA.len());
    for enc in automatic.chain(manual) {
        let b = garbage(&mut r, 30_000);
        let mut doc = Document::new(Snapshot::from_source(Source::from_bytes(b, enc), enc));
        for _ in 0..6 {
            let old = doc.snapshot().len();
            let u = enc.unit() as u64;
            let mut at = |n: u64| r.below(n / u + 1) * u;
            let (a, b) = (at(old), at(old));
            let mut new = vec![b'\n'; at(6000) as usize];
            let (start, end) = (a.min(b), a.max(b));
            if doc.snapshot().cr_only() && enc.count_newlines(&new) > 0 {
                let before = doc.snapshot().clone();
                assert!(doc.try_edit(start, end, &new, 0, EditKind::Single).is_err());
                assert!(doc.snapshot().same_as(&before));
                new.fill(b'\r');
            }
            doc.try_edit(start, end, &new, 0, EditKind::Single).unwrap();
            let s = doc.snapshot();
            assert_eq!(s.len(), old - (end - start) + new.len() as u64);
            for p in [old, old + 1, old / 2, a, b, u64::MAX / 2, s.len()] {
                assert!(s.row_start(p, B).unwrap() <= s.len());
                assert!(s.next_row(p, B).unwrap().is_none_or(|n| n <= s.len()));
                assert!(s.prev_row(p, B).unwrap().is_none_or(|n| n <= s.len()));
                s.line_of(p, B);
                s.line_start(p, B);
                s.read(p, p + 100, B);
            }
        }
    }
}

/// Another program rewrites the file, same size, after its lines were counted.
#[test]
fn a_file_rewritten_after_indexing() {
    let mut r = Rng(5);
    for (before, after) in [("a\n", "bb"), ("bb", "a\n"), ("a\n", "\n\n")] {
        let p = support::TempFile::new("rewrite", before.repeat(700_000).as_bytes());
        let src = Source::from_file(&p, open_shared(&p).unwrap(), 1_400_000, Arc::new(|| {}));
        assert!(src.build_index(Enc::Utf8, 2, &AtomicBool::new(false), &|_| {}));
        assert_eq!(&src.chunk(0, B).unwrap()[..2], before.as_bytes());
        std::fs::write(&p, after.repeat(700_000)).unwrap();
        src.drop_pages();
        assert_eq!(&src.chunk(0, B).unwrap()[..2], after.as_bytes());
        let mut doc = Document::new(Snapshot::from_source(src, Enc::Utf8));
        let mut bytes = after.repeat(700_000).into_bytes();
        assert_eq!(doc.snapshot().line_start(0, B), Some(0));
        assert_eq!(doc.snapshot().line_of(0, B), Some(0));
        for i in 0..300 {
            let s = doc.snapshot().clone();
            let at = r.below(s.len() + 1);
            if let Some(n) = s.line_of(at, B) {
                s.line_start(n, B).inspect(|&x| assert!(x <= s.len()));
            }
            s.line_start(r.below(700_000), B).inspect(|&x| assert!(x <= s.len()));
            if i % 3 == 0 {
                let end = (at + r.below(3000)).min(s.len());
                doc.edit(at, end, b"x\ny", at, EditKind::Single);
                bytes.splice(at as usize..end as usize, b"x\ny".iter().copied());
                assert_eq!(doc.snapshot().read(at, at + 3, B).unwrap(), b"x\ny");
                assert_eq!(doc.snapshot().len(), bytes.len() as u64);
            }
        }
        assert_eq!(doc.snapshot().read(0, doc.snapshot().len(), B).unwrap(), bytes);
    }
}

/// Text without any byte below 0x30 gives the double-byte encodings nothing to hold on to.
#[test]
fn searching_double_byte_noise_is_fast_and_can_stop() {
    deadline::within(Duration::from_secs(20), search_noisy_bytes);
}

fn search_noisy_bytes() {
    let t = Instant::now();
    for enc in [Enc::Big5, Enc::Gb18030] {
        let s = Snapshot::from_source(Source::from_bytes(vec![b'A'; 12 << 20], enc), enc);
        let q = Query::new("a", enc, false).unwrap();
        assert_eq!(q.count(&s, 1, &AtomicBool::new(false)).unwrap(), Some(12 << 20));
        assert_eq!(q.count(&s, 1, &AtomicBool::new(true)).unwrap(), None);
    }
    assert!(t.elapsed() < Duration::from_secs(20), "{:?}", t.elapsed());
}
