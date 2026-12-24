//! `cargo run --release --example diff -- <case>`: comparison timings on made-up
//! text. Run one case at a time under `/usr/bin/time -l` for the peak memory.
use fastedit_core::diff::{lines, merge, Limits, Options, Tag};
use fastedit_core::{Enc, Snapshot, Source};
use std::fmt::Write;
use std::sync::atomic::AtomicBool;
use std::time::Instant;

fn snap(s: String) -> Snapshot {
    Snapshot::from_source(Source::from_bytes(s.into_bytes(), Enc::Utf8), Enc::Utf8)
}
/// `n` lines; every `every`-th one carries `tag`.
fn text(n: usize, width: usize, every: usize, tag: &str) -> String {
    let mut s = String::new();
    for i in 0..n {
        let t = if every > 0 && i % every == every / 2 { tag } else { "" };
        writeln!(s, "{i:>9} {t}{}", "x".repeat(width)).unwrap();
    }
    s
}

fn main() {
    let case = std::env::args().nth(1).expect("edits | different | repeats | line | many | merge");
    // 100 MB is about a million lines of 100 bytes.
    let (a, b) = match case.as_str() {
        "edits" | "merge" => (text(950_000, 94, 0, ""), text(950_000, 94, 100, "new ")),
        "different" => (text(1_000_000, 10, 1, "a"), text(1_000_000, 10, 1, "b")),
        "repeats" => {
            let mix = |mut x: u64| -> String {
                (0..1_000_000)
                    .map(|_| {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        if x & 1 == 0 { "BEGIN\n" } else { "END;\n" }
                    })
                    .collect()
            };
            (mix(1), mix(2))
        }
        "line" => ("abc def ".repeat(13_000_000), "abc def ".repeat(13_000_000) + "!"),
        // More lines than are kept apart, all of them different.
        "many" => (text(6_000_000, 0, 1, "a"), text(6_000_000, 0, 1, "b")),
        _ => panic!("unknown case"),
    };
    let (len_a, len_b) = (a.len(), b.len());
    let base = (case == "merge").then(|| snap(text(950_000, 94, 137, "theirs ")));
    let (a, b) = (snap(a), snap(b));
    let no = AtomicBool::new(false);
    let t = Instant::now();
    if let Some(theirs) = base {
        let m = merge(&a, &b, &theirs, &Limits::default(), &no).unwrap().unwrap();
        println!("{case}: {:.0} ms, {} parts, coarse {}", t.elapsed().as_secs_f64() * 1e3, m.parts.len(), m.coarse);
        return;
    }
    let d = lines(&a, &b, &Options::default(), &no).unwrap().unwrap();
    let ms = t.elapsed().as_secs_f64() * 1e3;
    let changed = d.hunks.iter().filter(|h| h.tag != Tag::Same).count();
    println!(
        "{case}: {len_a} and {len_b} bytes, {ms:.0} ms, {changed} changes, {} moves, coarse {}",
        d.moves.len(),
        d.coarse
    );
}
