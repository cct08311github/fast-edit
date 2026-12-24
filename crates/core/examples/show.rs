use fastedit_core::diff::{lines, merge, words, Limits, Options, Part, Tag};
use fastedit_core::{Enc, Snapshot, Source};
use std::sync::atomic::AtomicBool;
fn enc(s: &str) -> Enc { match s { "big5" => Enc::Big5, "gb" => Enc::Gb18030, "u16le" => Enc::Utf16Le, "u16be" => Enc::Utf16Be, _ => Enc::Utf8 } }
fn show(b: &[u8], e: Enc) -> String { String::from_utf16_lossy(&e.decode(b).text).replace('\r', "␍") }
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let no = AtomicBool::new(false);
    let rd = |p: &str| std::fs::read(p).unwrap();
    if a[0] == "merge" {
        let (b, x, y) = (rd(&a[1]), rd(&a[2]), rd(&a[3]));
        let s = |v: &Vec<u8>| Snapshot::from_source(Source::from_bytes(v.clone(), Enc::Utf8), Enc::Utf8);
        let m = merge(&s(&b), &s(&x), &s(&y), &Limits::default(), &no).unwrap().unwrap();
        for p in &m.parts { match p {
            Part::Take(side, sp) => println!("--- {side:?} {:?}\n{}", sp.lines, show(&[&b,&x,&y][*side as usize][sp.bytes.start as usize..sp.bytes.end as usize], Enc::Utf8)),
            Part::Conflict { base, ours, theirs } => println!("!!! CONFLICT base {:?}\n<<<\n{}|||\n{}===\n{}>>>", base.lines, show(&x[ours.bytes.start as usize..ours.bytes.end as usize], Enc::Utf8), show(&b[base.bytes.start as usize..base.bytes.end as usize], Enc::Utf8), show(&y[theirs.bytes.start as usize..theirs.bytes.end as usize], Enc::Utf8)),
        } }
        return;
    }
    let bits: u64 = a[0].parse().unwrap();
    let (ea, eb) = (enc(a.get(3).map_or("", |s| s)), enc(a.get(4).or(a.get(3)).map_or("", |s| s)));
    let (x, y) = (rd(&a[1]), rd(&a[2]));
    let o = Options { ignore_space: bits & 1 != 0, ignore_case: bits & 2 != 0, ignore_blank: bits & 4 != 0, ignore_eol: bits & 8 != 0, ..Options::default() };
    let d = lines(&Snapshot::from_source(Source::from_bytes(x.clone(), ea), ea), &Snapshot::from_source(Source::from_bytes(y.clone(), eb), eb), &o, &no).unwrap().unwrap();
    println!("coarse {}", d.coarse);
    for h in &d.hunks {
        let (p, q) = (&x[h.old.bytes.start as usize..h.old.bytes.end as usize], &y[h.new.bytes.start as usize..h.new.bytes.end as usize]);
        println!("@@ {:?} old {:?} new {:?} eol {}", h.tag, h.old.lines, h.new.lines, h.eol);
        if h.tag == Tag::Same { continue; }
        for l in show(p, ea).lines() { println!("-{l}"); }
        for l in show(q, eb).lines() { println!("+{l}"); }
        if h.tag == Tag::Change && h.old.lines.end - h.old.lines.start == h.new.lines.end - h.new.lines.start {
            let split = |b: &'_ [u8], e: Enc| -> Vec<Vec<u8>> { let mut v = vec![]; let mut i = 0; while let Some(n) = e.after_nth_newline(&b[i..], 1) { v.push(b[i..i + n].to_vec()); i += n; } if i < b.len() { v.push(b[i..].to_vec()) } v };
            for (l, r) in split(p, ea).iter().zip(split(q, eb).iter()) {
                match words(l, ea, r, eb, &o) {
                    None => println!("   words: whole line"),
                    Some(ps) => { let s: Vec<String> = ps.iter().filter(|p| p.tag != Tag::Same).map(|p| format!("[{}→{}]", show(&l[p.old.clone()], ea), show(&r[p.new.clone()], eb))).collect(); println!("   words: {}", s.join(" ")); }
                }
            }
        }
    }
    for m in &d.moves { println!("MOVE old {:?} -> new {:?}", m.old.lines, m.new.lines); }
}
