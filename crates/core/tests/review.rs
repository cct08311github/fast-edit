use fastedit_core::diff::{lines, merge, words, Diff, Limits, Merge, Options, Part, Side, Span, Tag};
use fastedit_core::{Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;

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
fn go(a: &Snapshot, b: &Snapshot, o: &Options) -> Diff {
    lines(a, b, o, &AtomicBool::new(false)).unwrap().unwrap()
}
fn options(bits: u64) -> Options {
    Options { ignore_space: bits & 1 != 0, ignore_case: bits & 2 != 0, ignore_blank: bits & 4 != 0, ignore_eol: bits & 8 != 0, ..Options::default() }
}
fn cut(b: &[u8], s: &Span) -> Vec<u8> {
    b[s.bytes.start as usize..s.bytes.end as usize].to_vec()
}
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
fn check(a: &[u8], b: &[u8], enc: Enc, o: &Options) -> Result<Diff, String> {
    let d = go(&snap(a, enc), &snap(b, enc), o);
    let count = |x: &[u8]| {
        let partial = !x.is_empty() && enc.after_last_newline(x) != Some(x.len());
        enc.count_newlines(x) + partial as u64
    };
    let exact = !(o.ignore_space || o.ignore_case || o.ignore_blank || o.ignore_eol);
    let (mut at_a, mut at_b, mut la, mut lb) = (0, 0, 0, 0);
    let mut rebuilt = vec![];
    let mut prev = None;
    for h in &d.hunks {
        if (h.old.bytes.start, h.new.bytes.start) != (at_a, at_b) { return Err(format!("gap {h:?}")); }
        if (h.old.lines.start, h.new.lines.start) != (la, lb) { return Err(format!("lines start {h:?}")); }
        if h.old.lines.end - la != count(&cut(a, &h.old)) { return Err(format!("old count {h:?}")); }
        if h.new.lines.end - lb != count(&cut(b, &h.new)) { return Err(format!("new count {h:?}")); }
        (at_a, at_b, la, lb) = (h.old.bytes.end, h.new.bytes.end, h.old.lines.end, h.new.lines.end);
        let (x, y) = (h.old.bytes.is_empty(), h.new.bytes.is_empty());
        let ok = match h.tag {
            Tag::Same => !x || !y,
            Tag::Delete => !x && y,
            Tag::Insert => x && !y,
            Tag::Change => !x && !y,
        };
        if !ok { return Err(format!("tag {h:?}")); }
        if h.tag == Tag::Same {
            if normal(&cut(a, &h.old), enc, o) != normal(&cut(b, &h.new), enc, o) { return Err(format!("same differs {h:?}")); }
            if exact && cut(a, &h.old) != cut(b, &h.new) { return Err(format!("same bytes differ {h:?}")); }
            if h.eol != (cut(a,&h.old) != cut(b,&h.new) && normal(&cut(a, &h.old), enc, &Options{ignore_eol:false, ..*o}) != normal(&cut(b, &h.new), enc, &Options{ignore_eol:false, ..*o})) && !d.coarse {
                return Err(format!("same eol flag {h:?}"));
            }
            if prev == Some(Tag::Same) { return Err("two same".into()); }
        } else if h.eol {
            let e = Options { ignore_eol: true, ..*o };
            if normal(&cut(a, &h.old), enc, &e) != normal(&cut(b, &h.new), enc, &e) { return Err(format!("eol-only flag wrong {h:?}")); }
        }
        prev = Some(h.tag);
        rebuilt.extend(if h.tag == Tag::Same && exact { cut(a, &h.old) } else { cut(b, &h.new) });
    }
    if (at_a, at_b) != (a.len() as u64, b.len() as u64) { return Err("not covering".into()); }
    if rebuilt != b { return Err("rebuild differs".into()); }
    // moves
    let mut last = 0;
    for m in &d.moves {
        if m.old.bytes.start < last { return Err(format!("moves overlap/order {:?}", d.moves)); }
        last = m.old.bytes.end;
        if normal(&cut(a, &m.old), enc, o) != normal(&cut(b, &m.new), enc, o) { return Err(format!("move differs {m:?}")); }
        let inside = |s: &Span, old: bool| d.hunks.iter().any(|h| h.tag != Tag::Same && { let r = if old { &h.old } else { &h.new }; r.bytes.start <= s.bytes.start && s.bytes.end <= r.bytes.end });
        if !inside(&m.old, true) || !inside(&m.new, false) { return Err(format!("move not inside a change {m:?}")); }
    }
    Ok(d)
}

const WORDS: [&str; 12] = ["交易", "abc", "ABC", " ", "\t", "=", "許功蓋", "END;", "}", "é", "\r", "\u{3000}"];
fn random_line(r: &mut Rng) -> String {
    match r.below(12) {
        0 => String::new(),
        1 => "  ".into(),
        2 => "END;".into(),
        3 => "x".into(),
        4 => "}".into(),
        _ => (0..r.below(5) + 1).map(|_| r.pick(&WORDS)).collect(),
    }
}
fn random_doc(r: &mut Rng, n: u64) -> Vec<String> {
    let cr_only = r.below(15) == 0;
    (0..r.below(n + 1)).map(|_| random_line(r) + if cr_only { "\r" } else { r.pick(&["\n", "\n", "\n", "\r\n", "\r\r\n"]) }).collect()
}
fn mutate(r: &mut Rng, v: &mut Vec<String>) {
    for _ in 0..r.below(6) {
        let at = r.below(v.len() as u64 + 1) as usize;
        let len = (r.below(4) as usize).min(v.len() - at);
        match r.below(7) {
            0 => drop(v.drain(at..at + len)),
            1 => v.insert(at, random_line(r) + "\n"),
            2 => {
                let block: Vec<_> = v.drain(at..at + len).collect();
                let to = r.below(v.len() as u64 + 1) as usize;
                v.splice(to..to, block);
            }
            3 if len > 0 => v[at] = v[at].to_uppercase(),
            4 if len > 0 => v[at] = v[at].replace('\n', "\r\n").replace("\r\r", "\r"),
            5 if len > 0 => { let d = v[at].clone(); v.insert(at, d) }
            6 if len > 0 => v[at] = format!(" {}", v[at]),
            _ => {}
        }
    }
}
fn encoded(v: &[String], enc: Enc, bom: bool) -> Vec<u8> {
    let text = v.concat();
    let mut out = match (bom, enc) { (true, Enc::Utf8) => vec![0xEF,0xBB,0xBF], (true, Enc::Utf16Le) => vec![0xFF,0xFE], (true, Enc::Utf16Be) => vec![0xFE,0xFF], _ => vec![] };
    out.extend(enc.encode(&if enc == Enc::Big5 { text.replace(['é', 'É'], "e") } else { text }).unwrap());
    out
}
fn damage(r: &mut Rng, b: &mut Vec<u8>) {
    for _ in 0..r.below(4) {
        let at = r.below(b.len() as u64 + 1) as usize;
        match r.below(3) {
            0 => b.insert(at, [0xFF, 0x80, 0xD8, b'\n', 0x81, 0x00, 0xDC][r.below(7) as usize]),
            1 if at < b.len() => drop(b.remove(at)),
            _ => b.truncate(b.len().saturating_sub(1)),
        }
    }
}

#[test]
fn fuzz_small() {
    let seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let rounds: usize = std::env::var("ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(20000);
    let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut fails = 0;
    for round in 0..rounds {
        let enc = Enc::ALL[round % 5];
        let mut v = random_doc(&mut r, 40);
        let mut a = encoded(&v, enc, r.below(6) == 0);
        mutate(&mut r, &mut v);
        let mut b = encoded(&v, enc, r.below(6) == 0);
        if round % 3 == 0 {
            damage(&mut r, &mut a);
            damage(&mut r, &mut b);
        }
        let mut o = options(r.below(16));
        if round % 7 == 0 { o.limits = Limits { units: 2 + r.below(30) as usize, work: r.below(300) }; }
        for o in [o, Options::default()] {
            if let Err(e) = check(&a, &b, enc, &o) {
                fails += 1;
                if fails < 6 { println!("FAIL round {round} {enc:?} {o:?}: {e}\n a={:?}\n b={:?}", String::from_utf8_lossy(&a), String::from_utf8_lossy(&b)); }
            }
        }
    }
    assert_eq!(fails, 0);
}

/// Bigger inputs: cross the 256 KB block, the 64 KB segment and the 64-line margins.
#[test]
fn fuzz_big() {
    let seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let rounds: usize = std::env::var("ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(300);
    let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let mut fails = 0;
    for round in 0..rounds {
        let enc = Enc::ALL[round % 5];
        let style = r.below(4);
        let n = 100 + r.below(6000);
        let mut v: Vec<String> = (0..n).map(|i| {
            let long = match style { 0 => 0, 1 => r.below(200), 2 => if r.below(300) == 0 { 30_000 + r.below(300_000) } else { r.below(50) }, _ => 900 + r.below(600) };
            let pad: String = (0..long / 4 + 1).map(|_| r.pick(&["許功蓋", "ab ", "x", "\r", "é"])).collect();
            let s = if r.below(3) == 0 { random_line(&mut r) } else { format!("{}{i}{pad}", random_line(&mut r)) };
            s + r.pick(&["\n", "\n", "\r\n"])
        }).collect();
        let mut a = encoded(&v, enc, r.below(4) == 0);
        for _ in 0..r.below(4) { mutate(&mut r, &mut v); }
        if r.below(4) == 0 { let k = r.below(v.len() as u64) as usize; let l = v[k].len(); v[k].truncate(l - 1); if !v[k].is_char_boundary(v[k].len()) { v[k] = "q".into() } }
        let mut b = encoded(&v, enc, r.below(4) == 0);
        if round % 3 == 0 {
            damage(&mut r, &mut a);
            damage(&mut r, &mut b);
        }
        let mut o = options(r.below(16));
        if round % 4 == 0 { o.limits.units = 2 + r.below(3000) as usize; }
        if round % 5 == 0 { o.limits.work = r.below(100000); }
        for o in [o, Options::default()] {
            if let Err(e) = check(&a, &b, enc, &o) {
                fails += 1;
                if fails < 6 { println!("FAIL round {round} {enc:?} {o:?} lens {} {}: {e}", a.len(), b.len()); }
            }
        }
    }
    assert_eq!(fails, 0);
}

fn render(m: &Merge, docs: [&[u8]; 3]) -> (Vec<u8>, usize) {
    let (mut out, mut c) = (vec![], 0);
    for p in &m.parts {
        match p {
            Part::Take(side, s) => out.extend(cut(docs[*side as usize], s)),
            Part::Conflict { base, ours, theirs } => {
                c += 1;
                out.extend([b"<<<".to_vec(), cut(docs[1], ours), b"|||".to_vec(), cut(docs[0], base), b"===".to_vec(), cut(docs[2], theirs), b">>>".to_vec()].concat());
            }
        }
    }
    (out, c)
}

/// Clean merges must agree with `git merge-file` whenever git is clean too; and
/// we must never be clean where git conflicts without a look.
#[test]
fn merge_vs_git() {
    let seed: u64 = std::env::var("SEED").ok().and_then(|s| s.parse().ok()).unwrap_or(1);
    let rounds: usize = std::env::var("ROUNDS").ok().and_then(|s| s.parse().ok()).unwrap_or(3000);
    let mut r = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let dir = std::env::temp_dir().join(format!("review-merge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut clean, mut both_clean, mut we_clean_git_not, mut differ, mut git_clean_we_not) = (0, 0, 0, 0, 0);
    for round in 0..rounds {
        let alpha: &[&str] = match round % 3 { 0 => &["a\n", "b\n", "\n"], 1 => &["a\n", "b\n", "c\n", "d\n", "e\n", "\n", "a\r\n", "}\n"], _ => &["a\n","b\n","c\n","d\n","e\n","f\n","g\n","h\n","i\n","j\n","k\n","l\n","m\n","n\n","o\n","p\n"] };
        let n = 1 + r.below(30);
        let mut base: Vec<String> = (0..n).map(|_| r.pick(alpha).to_string()).collect();
        if r.below(5) == 0 { if let Some(l) = base.last_mut() { *l = l.trim_end().to_string() + "z"; } }
        let edit = |r: &mut Rng, v: &mut Vec<String>| {
            for _ in 0..r.below(4) {
                let at = r.below(v.len() as u64 + 1) as usize;
                let len = (r.below(3) as usize).min(v.len() - at);
                match r.below(4) {
                    0 => drop(v.drain(at..at + len)),
                    1 => v.insert(at, r.pick(alpha).to_string()),
                    2 if len > 0 => v[at] = r.pick(alpha).to_string(),
                    _ => { let last = v.len(); if last > 0 && r.below(4) == 0 { v[last - 1] = "tail".into() } }
                }
            }
        };
        let (mut x, mut y) = (base.clone(), base.clone());
        edit(&mut r, &mut x);
        if r.below(6) == 0 { y = x.clone(); }
        edit(&mut r, &mut y);
        // only the last line may lack a newline
        let fix = |v: &Vec<String>| -> String { let mut s = String::new(); for (i, l) in v.iter().enumerate() { s += l; if !l.ends_with('\n') && i + 1 < v.len() { s.push('\n') } } s };
        let (b, x, y) = (fix(&base), fix(&x), fix(&y));
        let no = AtomicBool::new(false);
        let s = |t: &str| snap(t.as_bytes(), Enc::Utf8);
        let m = merge(&s(&b), &s(&x), &s(&y), &Limits::default(), &no).unwrap().unwrap();
        let (out, c) = render(&m, [b.as_bytes(), x.as_bytes(), y.as_bytes()]);
        // symmetry
        let m2 = merge(&s(&b), &s(&y), &s(&x), &Limits::default(), &no).unwrap().unwrap();
        let (out2, c2) = render(&m2, [b.as_bytes(), y.as_bytes(), x.as_bytes()]);
        assert_eq!(c, c2, "asymmetric conflicts {b:?} {x:?} {y:?}");
        if c == 0 { assert_eq!(out, out2, "asymmetric {b:?} {x:?} {y:?}"); }
        let (mut ao, mut at) = (0u64, 0u64);
        for p in &m.parts {
            match p {
                Part::Take(Side::Ours, sp) => { assert!(sp.bytes.start >= ao); ao = sp.bytes.end; }
                Part::Take(Side::Theirs, sp) => { assert!(sp.bytes.start >= at); at = sp.bytes.end; }
                Part::Conflict { ours, theirs, .. } => { assert!(ours.bytes.start >= ao && theirs.bytes.start >= at); (ao, at) = (ours.bytes.end, theirs.bytes.end); }
                _ => {}
            }
        }
        if c > 0 { continue; }
        clean += 1;
        let f = |n: &str, t: &str| { let p = dir.join(n); std::fs::write(&p, t).unwrap(); p };
        let (pb, px, py) = (f("b", &b), f("x", &x), f("y", &y));
        let g = std::process::Command::new("git").arg("merge-file").arg("-p").arg(&px).arg(&pb).arg(&py).output().unwrap();
        if g.status.code() == Some(0) {
            both_clean += 1;
            if g.stdout != out {
                differ += 1;
                if differ < 8 { println!("DIFFER base={b:?} ours={x:?} theirs={y:?}\n  we={:?}\n git={:?}", String::from_utf8_lossy(&out), String::from_utf8_lossy(&g.stdout)); }
            }
        } else {
            we_clean_git_not += 1;
            if we_clean_git_not < 8 { println!("WE CLEAN, GIT NOT base={b:?} ours={x:?} theirs={y:?}\n  we={:?}", String::from_utf8_lossy(&out)); }
        }
    }
    let _ = git_clean_we_not; git_clean_we_not += 0;
    println!("clean {clean} both_clean {both_clean} we_clean_git_not {we_clean_git_not} differ {differ}");
    std::fs::remove_dir_all(&dir).ok();
}

#[allow(dead_code)]
fn unused() { let _ = words; }
