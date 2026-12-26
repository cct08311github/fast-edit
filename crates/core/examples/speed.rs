//! `cargo run --release --example speed -- <file>`: engine timings without a UI.
use fastedit_core::{search::Query, source::open_shared, Access, Document, EditKind, Enc, Snapshot, Source};
use std::{path::Path, sync::atomic::AtomicBool, sync::Arc, time::Instant};
fn main() {
    let p = std::env::args().nth(1).expect("file");
    let p = Path::new(&p);
    let time = |name: &str, f: &mut dyn FnMut()| {
        let t = Instant::now();
        f();
        println!("{name:<28}{:>10.2} ms", t.elapsed().as_secs_f64() * 1e3);
    };
    let no = AtomicBool::new(false);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let file = open_shared(p).unwrap();
    let len = file.metadata().unwrap().len();
    let src = Source::from_file(p, file, len, Arc::new(|| {}));
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    time("first screen", &mut || rows(&snap, 0));
    time("last screen", &mut || rows(&snap, snap.row_start(len - 9000, Access::Block).unwrap()));
    time("line index", &mut || assert!(src.build_index(Enc::Utf8, threads, &no, &|_| {})));
    let mut doc = Document::new(snap);
    doc.index_ready();
    let mid = doc.snapshot().row_start(len / 2, Access::Block).unwrap();
    time("1000 inserts in the middle", &mut || {
        for i in 0..1000 {
            doc.edit(mid + i, mid + i, b"x", mid + i, EditKind::Typing);
            rows(doc.snapshot(), mid);
        }
    });
    let q = Query::new("NEEDLE_XYZ", Enc::Utf8, true).unwrap();
    time("find to the end", &mut || assert!(q.next(doc.snapshot(), 0, &no).unwrap().is_some()));
    time("count all matches", &mut || assert!(q.count(doc.snapshot(), threads, &no).unwrap().is_some()));
}
fn rows(s: &Snapshot, mut at: u64) {
    for _ in 0..60 {
        match s.next_row(at, Access::Block).unwrap() {
            Some(n) => at = n,
            None => break,
        }
    }
}
