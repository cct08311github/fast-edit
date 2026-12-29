//! `cargo run --release --example speed -- <file>`: engine timings without a UI.
use fastedit_core::{search::Query, source::open_shared, Access, Document, EditKind, Enc, Snapshot, Source};
use std::{io, path::PathBuf, sync::atomic::AtomicBool, sync::Arc, time::Instant};

fn time<T>(name: &str, f: impl FnOnce() -> T) -> T {
    let t = Instant::now();
    let result = f();
    println!("{name:<28}{:>10.2} ms", t.elapsed().as_secs_f64() * 1e3);
    result
}

fn main() -> io::Result<()> {
    let p = std::env::args_os().nth(1).map(PathBuf::from)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "usage: speed <file>"))?;
    let no = AtomicBool::new(false);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let file = open_shared(&p)?;
    let len = file.metadata()?.len();
    let src = Source::from_file(&p, file, len, Arc::new(|| {}));
    let snap = Snapshot::from_source(src.clone(), Enc::Utf8);
    time("first screen", || rows(&snap, 0))?;
    time("last screen", || {
        let at = snap.row_start(len.saturating_sub(9000), Access::Block).ok_or(io::ErrorKind::UnexpectedEof)?;
        rows(&snap, at)
    })?;
    if !time("line index", || src.build_index(Enc::Utf8, threads, &no, &|_| {})) {
        return Err(io::Error::other("could not index the file"));
    }
    let mut doc = Document::new(snap.resolve(&no)?);
    let mid = doc.snapshot().row_start(len / 2, Access::Block).ok_or(io::ErrorKind::UnexpectedEof)?;
    time("1000 inserts in the middle", || -> io::Result<()> {
        for i in 0..1000 {
            doc.try_edit(mid + i, mid + i, b"x", mid + i, EditKind::Typing)?;
            rows(doc.snapshot(), mid)?;
        }
        Ok(())
    })?;
    let q = Query::new("NEEDLE_XYZ", Enc::Utf8, true).expect("ASCII is UTF-8");
    let first = time("find to the end", || q.next(doc.snapshot(), 0, &no))?;
    let count = time("count all matches", || q.count(doc.snapshot(), threads, &no))?.ok_or(io::ErrorKind::Interrupted)?;
    println!("first match: {first:?}, count: {count}");
    Ok(())
}

fn rows(s: &Snapshot, mut at: u64) -> io::Result<()> {
    for _ in 0..60 {
        match s.next_row(at, Access::Block).ok_or(io::ErrorKind::UnexpectedEof)? {
            Some(n) => at = n,
            None => break,
        }
    }
    Ok(())
}
