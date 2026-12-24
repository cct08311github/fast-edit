//! Folding search against the table file, the shared cases and a search that compares character by character.
use fastedit_core::folding::fold;
use fastedit_core::{search::Query, Document, EditKind, Enc, Snapshot, Source};
use std::ops::Range;
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const TABLE: &[u8] = include_bytes!("../data/folding.txt");
const CASES: &str = include_str!("../data/folding-cases.json");

struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        if n == 0 { 0 } else { (self.0 >> 11) % n }
    }
}
fn no() -> AtomicBool {
    AtomicBool::new(false)
}
fn snapshot(b: Vec<u8>, enc: Enc) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(b, enc), enc)
}

fn sha256(data: &[u8]) -> String {
    // The constants are the fractional parts of the roots of the first primes.
    let primes: Vec<u32> = (2..).filter(|&n| (2..n).all(|d| n % d != 0)).take(64).collect();
    let frac = |x: f64| ((x - x.floor()) * 4294967296.0) as u32;
    let k: Vec<u32> = primes.iter().map(|&p| frac((p as f64).cbrt())).collect();
    let mut h: Vec<u32> = primes[..8].iter().map(|&p| frac((p as f64).sqrt())).collect();
    let mut m = data.to_vec();
    m.push(0x80);
    m.resize((m.len() + 8).next_multiple_of(64) - 8, 0);
    m.extend((data.len() as u64 * 8).to_be_bytes());
    for block in m.chunks(64) {
        let mut w = [0u32; 64];
        for i in 0..64 {
            w[i] = if i < 16 {
                u32::from_be_bytes(block[i * 4..i * 4 + 4].try_into().unwrap())
            } else {
                let (a, b) = (w[i - 15], w[i - 2]);
                let s0 = a.rotate_right(7) ^ a.rotate_right(18) ^ (a >> 3);
                let s1 = b.rotate_right(17) ^ b.rotate_right(19) ^ (b >> 10);
                w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1)
            };
        }
        let mut v: [u32; 8] = h[..].try_into().unwrap();
        for i in 0..64 {
            let [a, b, c, d, e, f, g, x] = v;
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = x.wrapping_add(s1).wrapping_add((e & f) ^ (!e & g)).wrapping_add(k[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            v = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        h.iter_mut().zip(v).for_each(|(h, v)| *h = h.wrapping_add(v));
    }
    h.iter().map(|x| format!("{x:08x}")).collect()
}

/// The data lines without comments.
fn data_lines() -> Vec<&'static str> {
    let text = std::str::from_utf8(TABLE).unwrap();
    text.lines().filter(|l| !l.starts_with('#')).map(|l| l.split('#').next().unwrap().trim_end()).collect()
}

#[test]
fn the_data_files_are_the_published_ones() {
    assert_eq!(sha256(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    assert_eq!(sha256(TABLE), "240beed85c59a35e4fc4411bad69e4d0037520c7e03a27d8647cff0127b78ffe");
    assert_eq!(sha256(CASES.as_bytes()), "35d43f3617a266ecdb8618b8ee222cc39eaf8f6c4032219c0620cb453551997b");
    let header = std::str::from_utf8(TABLE).unwrap();
    let stated = header.lines().find_map(|l| l.strip_prefix("# sha256: ")).unwrap();
    let data: String = data_lines().iter().map(|l| format!("{l}\n")).collect();
    assert_eq!(sha256(data.as_bytes()), stated);
}

#[test]
fn classes_do_not_overlap_and_folding_is_stable() {
    let mut want: Vec<u16> = (0..=u16::MAX).collect();
    let mut seen = std::collections::HashSet::new();
    for line in data_lines() {
        let class: Vec<u16> = line.split(' ').map(|h| u16::from_str_radix(h, 16).unwrap()).collect();
        for &u in &class {
            assert!(seen.insert(u), "{u:04X} is in two classes");
            assert!(!(0xD800..0xE000).contains(&u));
            want[u as usize] = class[0];
        }
    }
    for u in 0..=u16::MAX {
        assert_eq!(fold(u), want[u as usize], "{u:04X}");
        assert_eq!(fold(fold(u)), fold(u), "{u:04X}");
    }
}

/// The pairs of one list in the cases file.
fn pairs(list: &str) -> Vec<(String, String)> {
    // The file has "equal" first, then "unequal", and nothing else in quotes after them.
    let body = CASES.split(&format!("\"{list}\"")).nth(1).unwrap();
    let body = body.split("\"unequal\"").next().unwrap();
    assert!(!body.contains('\\'), "escapes are not read");
    let strings: Vec<&str> = body.split('"').skip(1).step_by(2).collect();
    strings.chunks(2).map(|p| (p[0].to_string(), p[1].to_string())).collect()
}

#[test]
fn shared_cases_both_ways() {
    let folded = |s: &str| s.encode_utf16().map(fold).collect::<Vec<_>>();
    let (equal, unequal) = (pairs("equal"), pairs("unequal"));
    let all = CASES.matches("[\"").count();
    assert_eq!(equal.len() + unequal.len(), all);
    for (list, same) in [(equal, true), (unequal, false)] {
        for (a, b) in list {
            assert_eq!(folded(&a) == folded(&b), same, "{a} {b}");
            for (find, text) in [(&a, &b), (&b, &a)] {
                for enc in Enc::ALL {
                    let Ok(doc) = enc.encode(text) else { continue };
                    let len = doc.len() as u64;
                    let hit = match Query::folded(find, enc) {
                        Ok(q) => q.next(&snapshot(doc, enc), 0, &no()).unwrap(),
                        Err(_) => None,
                    };
                    // A longer text cannot be in a shorter one; unequal pairs are never the whole text.
                    if same {
                        assert_eq!(hit, Some(0..len), "{enc:?} {find} in {text}");
                    } else {
                        assert_ne!(hit, Some(0..len), "{enc:?} {find} in {text}");
                    }
                }
            }
        }
    }
}

/// Every character of the document: where it is and what it reads as.
fn characters(enc: Enc, doc: &[u8]) -> Vec<(Range<u64>, Option<char>)> {
    let (mut at, mut out) = (0, Vec::new());
    while at < doc.len() {
        let (n, ok) = enc.char_len(&doc[at..]);
        let c = match enc {
            _ if !ok => None,
            Enc::Utf8 => std::str::from_utf8(&doc[at..at + n]).unwrap().chars().next(),
            Enc::Utf16Le | Enc::Utf16Be => {
                let units = doc[at..at + n].chunks(2).map(|p| {
                    let p = [p[0], p[1]];
                    if enc == Enc::Utf16Le { u16::from_le_bytes(p) } else { u16::from_be_bytes(p) }
                });
                char::decode_utf16(units).next().unwrap().ok()
            }
            _ if n == 1 && doc[at] < 0x80 => Some(doc[at] as char),
            _ => {
                let units = enc.decode(&doc[at..at + n]).text;
                let mut c = char::decode_utf16(units);
                match (c.next(), c.next()) {
                    (Some(Ok(c)), None) if c != '\u{FFFD}' => Some(c),
                    _ => None,
                }
            }
        };
        out.push((at as u64..(at + n) as u64, c));
        at += n;
    }
    out
}

fn folded_char(c: char) -> char {
    if c > '\u{FFFF}' { c } else { char::from_u32(fold(c as u16) as u32).unwrap() }
}

/// Every place the text is, overlapping ones too, found the simplest way.
fn occurrences(chars: &[(Range<u64>, Option<char>)], text: &str) -> Vec<Range<u64>> {
    let text: Vec<char> = text.chars().map(folded_char).collect();
    let doc: Vec<Option<char>> = chars.iter().map(|c| c.1.map(folded_char)).collect();
    doc.windows(text.len())
        .enumerate()
        .filter(|(_, w)| w.iter().zip(&text).all(|(d, &t)| *d == Some(t)))
        .map(|(i, _)| chars[i].0.start..chars[i + text.len() - 1].0.end)
        .collect()
}

/// `next`, `prev` and `count` against the simple search.
fn check(s: &Snapshot, doc: &[u8], texts: &[String], r: &mut Rng, walk: bool) -> u64 {
    let chars = characters(s.enc, doc);
    let mut total = 0;
    for text in texts {
        let Ok(q) = Query::folded(text, s.enc) else { continue };
        let all = occurrences(&chars, text);
        let mut apart: Vec<Range<u64>> = Vec::new();
        for m in &all {
            if apart.last().is_none_or(|l| l.end <= m.start) {
                apart.push(m.clone());
            }
        }
        let what = format!("{:?} {text:?} in {} bytes", s.enc, doc.len());
        total += apart.len() as u64;
        for threads in [1, 4] {
            assert_eq!(q.count(s, threads, &no()).unwrap(), Some(apart.len() as u64), "{what}");
        }
        if walk {
            let (mut at, mut found) = (0, Vec::new());
            while let Some(m) = q.next(s, at, &no()).unwrap() {
                at = m.end;
                found.push(m);
            }
            assert_eq!(found, apart, "{what}");
        }
        for _ in 0..6 {
            let p = r.below(doc.len() as u64 + 1);
            let want = all.iter().find(|m| m.start >= p);
            assert_eq!(q.next(s, p, &no()).unwrap().as_ref(), want, "{what} from {p}");
            let before: Vec<_> = all.iter().filter(|m| m.start < p).collect();
            match q.prev(s, p, &no()).unwrap() {
                None => assert!(before.is_empty(), "{what} before {p}"),
                // The last one, or one that the last ones overlap.
                Some(m) => {
                    assert!(before.contains(&&m), "{what} before {p}: {m:?}");
                    assert!(before.iter().all(|o| o.start < m.end), "{what} before {p}: {m:?}");
                }
            }
        }
    }
    total
}

/// Characters of the same and of different classes, of every width in every encoding.
const ALPHABET: [&str; 34] = [
    "a", "A", "ａ", "Ａ", "b", "1", "１", "①", " ", "　", ",", "，", "發", "发", "髮", "台", "臺", "檯", "后", "後", "里", "裡", "功", "許",
    "蓋", "é", "É", "\\", "0", "０", "𠀀", "😀", "€", "\n",
];

fn word(r: &mut Rng, letters: &[&str], len: u64) -> String {
    (0..len).map(|_| letters[r.below(letters.len() as u64) as usize]).collect()
}

/// Text in the encoding with damaged bytes in it. Line feeds keep double-byte text readable from any place.
fn document(r: &mut Rng, enc: Enc, letters: &[&str], size: usize) -> Vec<u8> {
    const DAMAGE: [u8; 12] = [0x80, 0x81, 0xFF, 0xA4, 0x40, 0x5C, 0xE7, 0x99, 0xD8, 0x30, 0x41, 0x00];
    let encoded: Vec<Vec<u8>> = letters.iter().filter_map(|l| enc.encode(l).ok()).collect();
    let newline = enc.encode("\n").unwrap();
    let mut out = Vec::new();
    let mut lined = 0;
    while out.len() < size {
        if r.below(12) == 0 {
            let n = enc.unit() * (1 + r.below(3) as usize);
            out.extend((0..n).map(|_| DAMAGE[r.below(DAMAGE.len() as u64) as usize]));
        } else {
            out.extend(&encoded[r.below(encoded.len() as u64) as usize]);
        }
        if out.len() > lined + 200 {
            out.extend(&newline);
            lined = out.len();
        }
    }
    out
}

/// The same bytes held in many pieces.
fn in_pieces(b: &[u8], enc: Enc, r: &mut Rng) -> Snapshot {
    let unit = enc.unit();
    let cut = |r: &mut Rng, left: usize| (unit * (1 + r.below(2000) as usize)).min(left);
    let first = cut(r, b.len());
    let mut d = Document::new(snapshot(b[..first].to_vec(), enc));
    let mut at = first;
    while at < b.len() {
        let n = cut(r, b.len() - at).max(1);
        d.edit(at as u64, at as u64, &b[at..at + n], 0, EditKind::Single);
        at += n;
    }
    d.snapshot().clone()
}

#[test]
fn small_documents_match_a_simple_search() {
    let mut r = Rng(0x5EED);
    let mut found = 0;
    for round in 0..150 {
        let enc = Enc::ALL[round % Enc::ALL.len()];
        let few: Vec<&str> = (0..3 + r.below(6)).map(|_| ALPHABET[r.below(ALPHABET.len() as u64) as usize]).collect();
        let size = 1 + r.below(3000) as usize;
        let doc = document(&mut r, enc, &few, size);
        let s = in_pieces(&doc, enc, &mut r);
        let mut texts: Vec<String> = (0..5).map(|_| {
            let n = 1 + r.below(4);
            word(&mut r, &few, n)
        }).collect();
        texts.push(word(&mut r, &ALPHABET, 2));
        found += check(&s, &doc, &texts, &mut r, true);
    }
    assert!(found > 2000, "{found}");
}

#[test]
fn steps_and_threads_do_not_change_what_is_found() {
    let mut r = Rng(11);
    for enc in Enc::ALL {
        // Longer than the first step of `next` and `prev` and than a step of `count`.
        let doc = document(&mut r, enc, &["a", "Ａ", "发", "髮", "功", "1", "１", " "], 4_500_000);
        let s = snapshot(doc.clone(), enc);
        let texts = ["a发a".to_string(), "発 1".to_string(), "Ａ功".to_string()];
        assert!(check(&s, &doc, &texts, &mut r, false) > 1000);
    }
}

#[test]
fn matches_across_every_step_boundary() {
    let step = 4 << 20;
    for enc in Enc::ALL {
        let needle = enc.encode("ａＢ發").unwrap();
        let pad = enc.encode("\n").unwrap();
        for back in 0..=needle.len() {
            let mut doc = pad.repeat((step - back) / pad.len());
            let at = doc.len() as u64;
            doc.extend(&needle);
            let end = doc.len() as u64;
            let s = snapshot(doc, enc);
            let q = Query::folded("Ab发", enc).unwrap();
            // Also a match that ends with the file.
            assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(at..end), "{enc:?} {back}");
            assert_eq!(q.prev(&s, end, &no()).unwrap(), Some(at..end), "{enc:?} {back}");
            assert_eq!(q.count(&s, 4, &no()).unwrap(), Some(1), "{enc:?} {back}");
        }
    }
}

/// A text that overlaps itself, in a file where it is everywhere: steps must agree on where matches start.
#[test]
fn overlapping_matches_are_counted_one_after_another() {
    let doc = "aＡAａa".repeat(1_000_000);
    let chars = doc.chars().count() as u64;
    let s = snapshot(doc.into_bytes(), Enc::Utf8);
    for n in [2, 3, 7] {
        let q = Query::folded(&"a".repeat(n), Enc::Utf8).unwrap();
        assert_eq!(q.count(&s, 4, &no()).unwrap(), Some(chars / n as u64), "{n}");
        let q = Query::new(&"a".repeat(n), Enc::Utf8, false).unwrap();
        let ascii = snapshot(vec![b'a'; 9_000_001], Enc::Utf8);
        assert_eq!(q.count(&ascii, 4, &no()).unwrap(), Some(9_000_001 / n as u64), "{n}");
    }
}

#[test]
fn lengths_are_those_of_the_document() {
    let s = snapshot("台北 ＡＢＣ abc 𠀀發".as_bytes().to_vec(), Enc::Utf8);
    let q = Query::folded("Abc", Enc::Utf8).unwrap();
    assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(7..16));
    assert_eq!(q.next(&s, 16, &no()).unwrap(), Some(17..20));
    assert_eq!(q.prev(&s, s.len(), &no()).unwrap(), Some(17..20));
    assert_eq!(Query::folded("𠀀发", Enc::Utf8).unwrap().next(&s, 0, &no()).unwrap(), Some(21..28));
    // Nothing outside the Basic Multilingual Plane is folded, not even case.
    let s = snapshot("𐐨".as_bytes().to_vec(), Enc::Utf8);
    assert_eq!(Query::folded("𐐀", Enc::Utf8).unwrap().next(&s, 0, &no()).unwrap(), None);
}

#[test]
fn another_character_of_the_class_is_enough() {
    // Big5 has no 发, but has 發 and 髮.
    assert!(Enc::Big5.encode("发").is_err());
    let s = snapshot(Enc::Big5.encode("頭髮發財").unwrap(), Enc::Big5);
    let q = Query::folded("发", Enc::Big5).unwrap();
    assert_eq!(q.next(&s, 0, &no()).unwrap(), Some(2..4));
    assert_eq!(q.count(&s, 2, &no()).unwrap(), Some(2));
    assert_eq!(Query::folded("a한", Enc::Big5).err(), Some('한'));
    let empty = Query::folded("", Enc::Big5).unwrap();
    assert!(empty.is_empty());
    assert_eq!(empty.count(&s, 2, &no()).unwrap(), Some(0));
}

#[test]
fn trail_and_damaged_bytes_are_not_matches() {
    // 0x5C ends 功 and 許; 0x41 ends some characters, too.
    let s = snapshot(Enc::Big5.encode("許功蓋＼許功蓋").unwrap(), Enc::Big5);
    assert_eq!(Query::folded("\\", Enc::Big5).unwrap().next(&s, 0, &no()).unwrap(), Some(6..8));
    for enc in Enc::ALL {
        let damage: &[u8] = if enc.unit() == 2 { &[0x00, 0xD8, 0x00, 0xD8] } else { &[0xFF, 0x80, 0xC1, 0xFF] };
        let s = snapshot(damage.repeat(100), enc);
        for text in ["?", "\u{FFFD}", "a"] {
            let Ok(q) = Query::folded(text, enc) else { continue };
            assert_eq!(q.count(&s, 1, &no()).unwrap(), Some(0), "{enc:?} {text}");
        }
    }
}

#[test]
fn hostile_text_takes_linear_time() {
    let t = Instant::now();
    let same = "aＡAａ".repeat(400_000);
    let near = format!("{}b", "a".repeat(2000));
    for enc in Enc::ALL {
        let s = snapshot(enc.encode(&same).unwrap(), enc);
        let q = Query::folded(&near, enc).unwrap();
        assert_eq!(q.next(&s, 0, &no()).unwrap(), None);
        assert_eq!(q.count(&s, 1, &no()).unwrap(), Some(0));
        assert_eq!(q.count(&s, 4, &AtomicBool::new(true)).unwrap(), None);
    }
    assert!(t.elapsed() < Duration::from_secs(30), "{:?}", t.elapsed());
}
