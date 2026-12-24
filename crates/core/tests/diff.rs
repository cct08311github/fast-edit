use fastedit_core::diff::{lines, merge, words, Diff, Limits, Merge, Options, Part, Side, Span, Tag};
use fastedit_core::source::open_shared;
use fastedit_core::{Enc, Snapshot, Source};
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
    fn pick<'a>(&mut self, v: &[&'a str]) -> &'a str {
        v[self.below(v.len() as u64) as usize]
    }
}
fn snap(b: &[u8], enc: Enc) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(b.to_vec(), enc), enc)
}
fn utf8(s: &str) -> Snapshot {
    snap(s.as_bytes(), Enc::Utf8)
}
fn all(s: &Snapshot) -> Vec<u8> {
    let mut v = vec![];
    s.read_into(0, s.len(), &mut v).unwrap();
    v
}
fn go(a: &Snapshot, b: &Snapshot, o: &Options) -> Diff {
    lines(a, b, o, &AtomicBool::new(false)).unwrap().unwrap()
}
fn exact() -> Options {
    Options::default()
}
fn options(bits: u64) -> Options {
    Options {
        ignore_space: bits & 1 != 0,
        ignore_case: bits & 2 != 0,
        ignore_blank: bits & 4 != 0,
        ignore_eol: bits & 8 != 0,
        ..Options::default()
    }
}
fn cut(b: &[u8], s: &Span) -> Vec<u8> {
    b[s.bytes.start as usize..s.bytes.end as usize].to_vec()
}

/// What two `Same` ranges must agree on under `o`.
fn normal(b: &[u8], enc: Enc, o: &Options) -> String {
    let text = String::from_utf16_lossy(&enc.decode(b).text);
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').map(|l| l.strip_suffix('\r').unwrap_or(l));
        let (body, eol) = body.map_or((line, ""), |l| (l, &line[l.len()..]));
        if o.ignore_blank && body.chars().all(char::is_whitespace) {
            continue;
        }
        for c in body.chars() {
            if o.ignore_space && c.is_whitespace() {
            } else if o.ignore_case {
                out.extend(c.to_lowercase());
            } else {
                out.push(c);
            }
        }
        out += if o.ignore_eol { "\n" } else { eol };
    }
    out
}

/// Hunks cover both sides in order, line numbers are right, and `new` can be rebuilt.
fn check(a: &[u8], b: &[u8], enc: Enc, o: &Options) -> Diff {
    let d = go(&snap(a, enc), &snap(b, enc), o);
    let count = |x: &[u8]| {
        let partial = !x.is_empty() && enc.after_last_newline(x) != Some(x.len());
        enc.count_newlines(x) + partial as u64
    };
    let (mut at_a, mut at_b, mut la, mut lb) = (0, 0, 0, 0);
    let mut rebuilt = vec![];
    for h in &d.hunks {
        assert_eq!((h.old.bytes.start, h.new.bytes.start), (at_a, at_b));
        assert_eq!((h.old.lines.start, h.new.lines.start), (la, lb));
        assert_eq!(h.old.lines.end - la, count(&cut(a, &h.old)), "{h:?}");
        assert_eq!(h.new.lines.end - lb, count(&cut(b, &h.new)), "{h:?}");
        (at_a, at_b, la, lb) = (h.old.bytes.end, h.new.bytes.end, h.old.lines.end, h.new.lines.end);
        let (x, y) = (h.old.bytes.is_empty(), h.new.bytes.is_empty());
        match h.tag {
            Tag::Same => assert!(!x || !y),
            Tag::Delete => assert!(!x && y),
            Tag::Insert => assert!(x && !y),
            Tag::Change => assert!(!x && !y),
        }
        if h.tag == Tag::Same {
            assert_eq!(normal(&cut(a, &h.old), enc, o), normal(&cut(b, &h.new), enc, o), "{o:?}");
        }
        let exact = !(o.ignore_space || o.ignore_case || o.ignore_blank || o.ignore_eol);
        rebuilt.extend(if h.tag == Tag::Same && exact { cut(a, &h.old) } else { cut(b, &h.new) });
    }
    assert_eq!((at_a, at_b), (a.len() as u64, b.len() as u64));
    assert!(rebuilt == b, "rebuild differs under {o:?}");
    d
}

const WORDS: [&str; 10] = ["交易", "abc", "ABC", " ", "\t", "=", "許功蓋", "END;", "}", "é"];
fn random_line(r: &mut Rng) -> String {
    match r.below(10) {
        0 => String::new(),
        1 => "  ".into(),
        2 => "END;".into(),
        _ => (0..r.below(5) + 1).map(|_| r.pick(&WORDS)).collect(),
    }
}
fn random_doc(r: &mut Rng, n: u64) -> Vec<String> {
    (0..r.below(n + 1)).map(|_| random_line(r) + r.pick(&["\n", "\n", "\n", "\r\n"])).collect()
}
fn mutate(r: &mut Rng, v: &mut Vec<String>) {
    for _ in 0..r.below(6) {
        let at = r.below(v.len() as u64 + 1) as usize;
        let len = (r.below(4) as usize).min(v.len() - at);
        match r.below(5) {
            0 => drop(v.drain(at..at + len)),
            1 => v.insert(at, random_line(r) + "\n"),
            2 => {
                let block: Vec<_> = v.drain(at..at + len).collect();
                let to = r.below(v.len() as u64 + 1) as usize;
                v.splice(to..to, block);
            }
            3 if len > 0 => v[at] = v[at].to_uppercase(),
            _ if len > 0 => v[at] = v[at].replace('\n', "\r\n").replace("\r\r", "\r"),
            _ => {}
        }
    }
}
fn encoded(v: &[String], enc: Enc) -> Vec<u8> {
    let text = v.concat();
    // Big5 has no accented Latin letters.
    enc.encode(&if enc == Enc::Big5 { text.replace(['é', 'É'], "e") } else { text }).unwrap()
}
/// Overwrites, removes or adds a few raw bytes, and maybe drops the last newline.
fn damage(r: &mut Rng, b: &mut Vec<u8>) {
    for _ in 0..r.below(4) {
        let at = r.below(b.len() as u64 + 1) as usize;
        match r.below(3) {
            0 => b.insert(at, [0xFF, 0x80, 0xD8, b'\n', 0x81][r.below(5) as usize]),
            1 if at < b.len() => drop(b.remove(at)),
            _ => b.truncate(b.len().saturating_sub(1)),
        }
    }
}

#[test]
fn random_documents_rebuild_under_every_option() {
    let mut r = Rng(0x1234_5678);
    for round in 0..3000 {
        let enc = Enc::ALL[round % 5];
        let mut v = random_doc(&mut r, 30);
        let mut a = encoded(&v, enc);
        mutate(&mut r, &mut v);
        let mut b = encoded(&v, enc);
        if round % 3 == 0 {
            damage(&mut r, &mut a);
            damage(&mut r, &mut b);
        }
        check(&a, &b, enc, &options(r.below(16)));
        check(&a, &b, enc, &exact());
    }
}

#[test]
fn small_limits_give_coarse_but_correct_results() {
    let mut r = Rng(99);
    let mut coarse = 0;
    for round in 0..600 {
        let enc = Enc::ALL[round % 5];
        let mut v = random_doc(&mut r, 200);
        let a = encoded(&v, enc);
        (0..8).for_each(|_| mutate(&mut r, &mut v));
        let b = encoded(&v, enc);
        let mut o = options(r.below(16));
        o.limits = Limits { units: 2 + r.below(20) as usize, work: r.below(200) };
        coarse += check(&a, &b, enc, &o).coarse as u32;
    }
    assert!(coarse > 100);
}

#[test]
fn long_documents_with_equal_ends_rebuild() {
    let mut r = Rng(41);
    for round in 0..600 {
        let enc = Enc::ALL[round % 5];
        let mut v: Vec<String> = (0..150 + r.below(300)).map(|i| format!("{}{i}\n", random_line(&mut r))).collect();
        let mut a = encoded(&v, enc);
        mutate(&mut r, &mut v);
        let mut b = encoded(&v, enc);
        if round % 3 == 0 {
            damage(&mut r, &mut a);
            damage(&mut r, &mut b);
        }
        let mut o = options(r.below(16));
        if round % 4 == 0 {
            o.limits.units = 2 + r.below(300) as usize;
        }
        check(&a, &b, enc, &o);
        check(&a, &b, enc, &exact());
    }
}

#[test]
fn as_good_as_the_best_answer_on_small_inputs() {
    let mut r = Rng(7);
    for _ in 0..3000 {
        let doc = |r: &mut Rng| -> Vec<&str> { (0..r.below(14)).map(|_| r.pick(&["a\n", "b\n", "c\n", "\n"])).collect() };
        let (a, b) = (doc(&mut r), doc(&mut r));
        let mut best = vec![vec![0usize; b.len() + 1]; a.len() + 1];
        for i in (0..a.len()).rev() {
            for j in (0..b.len()).rev() {
                best[i][j] = if a[i] == b[j] { best[i + 1][j + 1] + 1 } else { best[i + 1][j].max(best[i][j + 1]) };
            }
        }
        let d = check(a.concat().as_bytes(), b.concat().as_bytes(), Enc::Utf8, &exact());
        assert!(!d.coarse);
        let same: u64 = d.hunks.iter().filter(|h| h.tag == Tag::Same).map(|h| h.old.lines.end - h.old.lines.start).sum();
        assert_eq!(same as usize, best[0][0], "{a:?} {b:?}");
    }
}

fn tags(d: &Diff) -> Vec<(Tag, std::ops::Range<u64>, std::ops::Range<u64>)> {
    d.hunks.iter().map(|h| (h.tag, h.old.lines.clone(), h.new.lines.clone())).collect()
}

#[test]
fn line_endings_are_told_apart_or_ignored() {
    let d = go(&utf8("a\nb\nc\n"), &utf8("a\nb\r\nc\n"), &exact());
    assert_eq!(tags(&d), [(Tag::Same, 0..1, 0..1), (Tag::Change, 1..2, 1..2), (Tag::Same, 2..3, 2..3)]);
    assert!(d.hunks[1].eol);
    let d = go(&utf8("a\nb\nc\n"), &utf8("a\r\nb\r\nc"), &options(8));
    assert_eq!(tags(&d), [(Tag::Same, 0..3, 0..3)]);
    assert!(d.hunks[0].eol);
    let d = go(&utf8("a\nb\n"), &utf8("a\nB\r\n"), &exact());
    assert!(!d.hunks[1].eol, "the text differs too");
}

#[test]
fn each_option_hides_only_its_own_difference() {
    for (bit, a, b) in [(1, "a = 1\n", "\ta=1 \n"), (2, "Select\n", "SELECT\n"), (4, "a\nb\n", "a\n\n  \nb\n")] {
        assert!(go(&utf8(a), &utf8(b), &exact()).hunks.iter().any(|h| h.tag != Tag::Same));
        assert!(go(&utf8(a), &utf8(b), &options(bit)).hunks.iter().all(|h| h.tag == Tag::Same), "{bit}");
        assert!(go(&utf8(b), &utf8(a), &options(bit)).hunks.iter().all(|h| h.tag == Tag::Same), "{bit}");
    }
}

#[test]
fn encodings_are_compared_as_text() {
    let text = "許功蓋 abc\r\n交易編號\n\n一二三";
    let a = snap(&Enc::Big5.encode(text).unwrap(), Enc::Big5);
    for enc in Enc::ALL {
        let mut bytes = enc.encode(text).unwrap();
        // A byte order mark is not text.
        if enc == Enc::Utf16Le {
            bytes.splice(0..0, [0xFF, 0xFE]);
        }
        let b = snap(&bytes, enc);
        assert_eq!(tags(&go(&a, &b, &exact())), [(Tag::Same, 0..4, 0..4)], "{enc:?}");
    }
    // The same broken byte in two encodings is not the same character.
    let d = go(&snap(b"a\xFF\n", Enc::Big5), &snap(b"a\xFF\n", Enc::Utf8), &exact());
    assert_eq!(d.hunks[0].tag, Tag::Change);
    // Nor is it the replacement character.
    let d = go(&snap("a\u{FFFD}\n".as_bytes(), Enc::Utf8), &snap(b"a\xFF\n", Enc::Big5), &exact());
    assert_eq!(d.hunks[0].tag, Tag::Change);
}

#[test]
fn moved_blocks_are_marked() {
    let block = "procedure move_me\nbegin\n  update totals set amount = 0;\nend move_me;\n";
    let rest: String = (0..30).map(|i| format!("keep line number {i}\n")).collect();
    let d = go(&utf8(&format!("{block}{rest}")), &utf8(&format!("{rest}{block}")), &exact());
    assert_eq!(d.moves.len(), 1);
    assert_eq!((d.moves[0].old.lines.clone(), d.moves[0].new.lines.clone()), (0..4, 30..34));
    // Brackets and blank lines move about all the time.
    let noise = "  }\n\n  }\n\n";
    let d = go(&utf8(&format!("{noise}{rest}")), &utf8(&format!("{rest}{noise}")), &exact());
    assert!(d.moves.is_empty(), "{:?}", d.moves);
}

#[test]
fn a_new_block_is_not_cut_across_two() {
    let one = "PROCEDURE one\nBEGIN\n  x;\nEND;\n";
    let two = "PROCEDURE two\nBEGIN\n  y;\nEND;\n";
    let three = "PROCEDURE three\nBEGIN\n  x;\nEND;\n";
    for gap in ["", "\n"] {
        let a = [one, two].join(gap);
        let b = [one, three, two].join(gap);
        let d = go(&utf8(&a), &utf8(&b), &exact());
        let new: Vec<_> = d.hunks.iter().filter(|h| h.tag != Tag::Same).collect();
        assert_eq!(new.len(), 1);
        let text = String::from_utf8(cut(b.as_bytes(), &new[0].new)).unwrap();
        assert!(text.starts_with("PROCEDURE three") && text.trim_end().ends_with("END;"), "{text:?}");
    }
    // Appending after a block must not hand it the END; of the one before.
    let d = go(&utf8("a\nBEGIN\n  x;\nEND;\n"), &utf8("a\nBEGIN\n  x;\nEND;\nBEGIN\n  y;\nEND;\n"), &exact());
    assert_eq!(tags(&d), [(Tag::Same, 0..4, 0..4), (Tag::Insert, 4..4, 4..7)]);
}

fn word_changes(a: &str, b: &str, o: &Options) -> Option<(Vec<String>, Vec<String>)> {
    let p = words(a.as_bytes(), Enc::Utf8, b.as_bytes(), Enc::Utf8, o)?;
    let (mut x, mut y, mut at, mut bt) = (vec![], vec![], 0, 0);
    for p in p {
        assert_eq!((p.old.start, p.new.start), (at, bt));
        (at, bt) = (p.old.end, p.new.end);
        if p.tag != Tag::Same {
            x.push(a[p.old].to_string());
            y.push(b[p.new].to_string());
        }
    }
    assert_eq!((at, bt), (a.len(), b.len()));
    Some((x, y))
}

#[test]
fn words_within_a_line() {
    let w = |a, b| word_changes(a, b, &exact()).unwrap();
    assert_eq!(w("set total = total + 1;", "set total = count_all + 1;"), (vec!["total".into()], vec!["count_all".into()]));
    assert_eq!(w("金額合計後寫入", "金額總計後寫入"), (vec!["合".into()], vec!["總".into()]));
    // A combining mark stays with its letter.
    assert_eq!(w("one cafe two", "one cafe\u{301} two"), (vec!["cafe".into()], vec!["cafe\u{301}".into()]));
    assert_eq!(w("我 的 か 名", "我 的 か\u{3099} 名"), (vec!["か".into()], vec!["か\u{3099}".into()]));
    assert_eq!(w("ok 👍 go", "ok 👍🏽 go"), (vec!["👍".into()], vec!["👍🏽".into()]));
    assert!(word_changes("completely different words here", "nothing 一 個 也 不 同", &exact()).is_none());
    assert_eq!(word_changes("A  b;", "a b;", &options(3)).unwrap(), (vec![], vec![]));
    let long = "x ".repeat(100_000);
    assert!(words(long.as_bytes(), Enc::Utf8, long.as_bytes(), Enc::Utf8, &exact()).is_none());
}

#[test]
fn words_never_split_a_character() {
    let mut r = Rng(5);
    for round in 0..2000 {
        let enc = Enc::ALL[round % 5];
        let mut a = enc.encode(&random_line(&mut r)).unwrap_or_default();
        let mut b = enc.encode(&random_line(&mut r)).unwrap_or_default();
        a.extend(enc.encode(" same tail 尾").unwrap());
        b.extend(enc.encode(" same tail 尾").unwrap());
        if round % 2 == 0 {
            damage(&mut r, &mut b);
        }
        let Some(p) = words(&a, enc, &b, enc, &options(r.below(16))) else { continue };
        // Character starts, walked from the front so broken bytes have one answer.
        let starts = |x: &[u8]| {
            let mut v = vec![0];
            while v[v.len() - 1] < x.len() {
                v.push(v[v.len() - 1] + enc.char_len(&x[v[v.len() - 1]..]).0);
            }
            v
        };
        let (sa, sb) = (starts(&a), starts(&b));
        let (mut at, mut bt) = (0, 0);
        for p in p {
            assert_eq!((p.old.start, p.new.start), (at, bt));
            (at, bt) = (p.old.end, p.new.end);
            assert!(sa.contains(&at) && sb.contains(&bt));
        }
        assert_eq!((at, bt), (a.len(), b.len()));
    }
}

fn merged(base: &str, ours: &str, theirs: &str) -> (Merge, String) {
    let m = merge(&utf8(base), &utf8(ours), &utf8(theirs), &Limits::default(), &AtomicBool::new(false)).unwrap().unwrap();
    let out = render(&m, [base.as_bytes(), ours.as_bytes(), theirs.as_bytes()], false);
    (m, String::from_utf8(out).unwrap())
}
/// The merged bytes. Conflicts are written with markers, `theirs` first if `swap`.
fn render(m: &Merge, docs: [&[u8]; 3], swap: bool) -> Vec<u8> {
    let mut out = vec![];
    for p in &m.parts {
        match p {
            Part::Take(side, s) => out.extend(cut(docs[*side as usize], s)),
            Part::Conflict { base, ours, theirs } => {
                let (x, y) = (cut(docs[1], ours), cut(docs[2], theirs));
                let (x, y) = if swap { (y, x) } else { (x, y) };
                out.extend([b"<<<".to_vec(), x, b"|||".to_vec(), cut(docs[0], base), b"===".to_vec(), y, b">>>".to_vec()].concat());
            }
        }
    }
    out
}
fn conflicts(m: &Merge) -> usize {
    m.parts.iter().filter(|p| matches!(p, Part::Conflict { .. })).count()
}

#[test]
fn three_way_merge() {
    let base = "a\nb\nc\nd\ne\n";
    // Apart: both.
    let (m, out) = merged(base, "A\nb\nc\nd\ne\n", "a\nb\nc\nd\nE\n");
    assert_eq!((conflicts(&m), out.as_str()), (0, "A\nb\nc\nd\nE\n"));
    // The same: once.
    let (m, out) = merged(base, "a\nb\nX\nd\ne\n", "a\nb\nX\nd\ne\n");
    assert_eq!((conflicts(&m), out.as_str()), (0, "a\nb\nX\nd\ne\n"));
    // Next to each other, overlapping, or added at one place: ask.
    for (x, y) in [
        ("a\nB\nc\nd\ne\n", "a\nb\nC\nd\ne\n"),
        ("a\nB\nc\nd\ne\n", "a\nY\nc\nd\ne\n"),
        ("a\nx\nb\nc\nd\ne\n", "a\ny\nb\nc\nd\ne\n"),
        ("a\nx\nb\nc\nd\ne\n", "a\nB\nc\nd\ne\n"),
        ("a\nc\nd\ne\n", "a\nB\nc\nd\ne\n"),
    ] {
        assert_eq!(conflicts(&merged(base, x, y).0), 1, "{x:?} {y:?}");
    }
    // Where among equal lines a change falls is a guess, so nearby ones are not merged by it.
    let run = "top\nx\nx\nx\nx\nend\n";
    let (m, _) = merged(run, "top\nx\nx\nx\nend\n", "top\ny\nx\nx\nx\nend\n");
    assert_eq!(conflicts(&m), 1);
    // Untouched sides.
    assert_eq!(merged(base, base, "z\n").1, "z\n");
    assert_eq!(merged(base, "", base).1, "");
    assert_eq!(merged("", "", "").1, "");
}

#[test]
fn merge_keeps_each_side_s_edits_and_is_symmetric() {
    let mut r = Rng(11);
    let (mut clean, mut conflicted) = (0, 0);
    for round in 0..3000 {
        let n = 20 + r.below(40);
        let base: Vec<String> = (0..n).map(|i| format!("line {i}\n")).collect();
        // Separate edits, each on its own line, at least two apart.
        let (mut ours, mut theirs, mut both) = (base.clone(), base.clone(), base.clone());
        for i in (0..n as usize).step_by(3) {
            let new = match r.below(3) {
                0 => String::new(),
                1 => format!("new {i}\nmore {i}\n"),
                _ => format!("changed {i}\r\n"),
            };
            match r.below(5) {
                0 => (ours[i], both[i]) = (new.clone(), new),
                1 => (theirs[i], both[i]) = (new.clone(), new),
                2 => (ours[i], theirs[i], both[i]) = (new.clone(), new.clone(), new),
                _ => {}
            }
        }
        let (m, out) = merged(&base.concat(), &ours.concat(), &theirs.concat());
        assert_eq!((conflicts(&m), out), (0, both.concat()), "round {round}");

        let v = random_doc(&mut r, 25);
        let (mut x, mut y) = (v.clone(), v.clone());
        mutate(&mut r, &mut x);
        mutate(&mut r, &mut y);
        let (b, x, y) = (v.concat(), x.concat(), y.concat());
        let (m, out) = merged(&b, &x, &y);
        let other = merge(&utf8(&b), &utf8(&y), &utf8(&x), &Limits::default(), &AtomicBool::new(false)).unwrap().unwrap();
        assert_eq!(out.as_bytes(), render(&other, [b.as_bytes(), y.as_bytes(), x.as_bytes()], true), "{b:?} {x:?} {y:?}");
        if conflicts(&m) == 0 { clean += 1 } else { conflicted += 1 }
        // The base ranges come in order and cover the base where it is taken or in conflict.
        let mut at = 0;
        for p in &m.parts {
            match p {
                Part::Take(Side::Base, s) | Part::Conflict { base: s, .. } => {
                    assert!(s.bytes.start >= at);
                    at = s.bytes.end;
                }
                Part::Take(..) => {}
            }
        }
        // One side unchanged gives the other.
        assert_eq!(merged(&b, &x, &b).1, x);
        assert_eq!(merged(&b, &b, &y).1, y);
        assert_eq!(merged(&b, &x, &x).1, x);
    }
    assert!(clean > 300 && conflicted > 300, "{clean} {conflicted}");
}

#[test]
fn merge_under_small_limits_still_holds() {
    let mut r = Rng(23);
    for round in 0..400 {
        let mut v = random_doc(&mut r, 100);
        let base = v.concat();
        (0..3).for_each(|_| mutate(&mut r, &mut v));
        let changed = v.concat();
        let limits = Limits { units: 2 + r.below(10) as usize, work: r.below(50) };
        let (b, c) = (utf8(&base), utf8(&changed));
        for (x, y) in [(&c, &b), (&b, &c), (&c, &c)] {
            let m = merge(&b, x, y, &limits, &AtomicBool::new(false)).unwrap().unwrap();
            let out = render(&m, [base.as_bytes(), &all(x), &all(y)], false);
            assert_eq!(out, changed.as_bytes(), "round {round}");
        }
    }
}

#[test]
fn merge_needs_one_encoding() {
    let (a, b) = (utf8("a\n"), snap(b"a\n", Enc::Big5));
    assert!(merge(&a, &a, &b, &Limits::default(), &AtomicBool::new(false)).is_err());
}

#[test]
fn cancelling_returns_nothing() {
    let (a, b) = (utf8("a\n"), utf8("b\n"));
    let yes = AtomicBool::new(true);
    assert!(lines(&a, &b, &exact(), &yes).unwrap().is_none());
    assert!(merge(&a, &b, &a, &Limits::default(), &yes).unwrap().is_none());
}

#[test]
fn hostile_inputs_stay_bounded() {
    let same = "x\n".repeat(300_000);
    let more = "x\n".repeat(300_100);
    let d = check(same.as_bytes(), more.as_bytes(), Enc::Utf8, &exact());
    assert!(!d.coarse);
    let a: String = (0..200_000).map(|i| format!("a{i}\n")).collect();
    let b: String = (0..200_000).map(|i| format!("b{i}\n")).collect();
    assert!(!check(a.as_bytes(), b.as_bytes(), Enc::Utf8, &exact()).coarse);
    // Two kinds of line, shuffled differently: the worst case for the search.
    let mut r = Rng(3);
    let mut mix = |n| (0..n).map(|_| r.pick(&["a\n", "b\n"])).collect::<String>();
    let (a, b) = (mix(200_000), mix(200_000));
    let mut o = exact();
    o.limits.work = 3_000_000;
    assert!(check(a.as_bytes(), b.as_bytes(), Enc::Utf8, &o).coarse);
    // One huge line, with characters across every internal boundary.
    for enc in Enc::ALL {
        let line = enc.encode(&"許功蓋a\r".repeat(200_000)).unwrap();
        let mut other = line.clone();
        other.extend(enc.encode("!\n").unwrap());
        assert_eq!(check(&line, &other, enc, &exact()).hunks[0].tag, Tag::Change);
        assert_eq!(check(&line, &line, enc, &exact()).hunks[0].tag, Tag::Same);
        // Read the same however it is cut into blocks.
        let d = go(&snap(&line, enc), &utf8(&"許功蓋a\r".repeat(200_000)), &exact());
        assert_eq!(tags(&d), [(Tag::Same, 0..1, 0..1)], "{enc:?}");
    }
}

#[test]
fn a_big_file_read_from_disk() {
    let a: String = (0..200_000).map(|i| format!("row {i} 交易資料\r\n")).collect();
    let b = a.replacen("row 100000 ", "row changed ", 1);
    let p = std::env::temp_dir().join(format!("fastedit-{}-diff", std::process::id()));
    std::fs::write(&p, &a).unwrap();
    // Not indexed: the line count of the snapshot is unknown.
    let src = Source::from_file(&p, open_shared(&p).unwrap(), a.len() as u64, Arc::new(|| {}));
    let d = go(&Snapshot::from_source(src, Enc::Utf8), &utf8(&b), &exact());
    assert_eq!(
        tags(&d),
        [(Tag::Same, 0..100_000, 0..100_000), (Tag::Change, 100_000..100_001, 100_000..100_001), (Tag::Same, 100_001..200_000, 100_001..200_000)]
    );
    std::fs::remove_file(&p).unwrap();
}
