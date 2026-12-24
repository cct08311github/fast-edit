//! `cargo run --release --example table -- <file> [megabytes]`: times the table engine on
//! a file, first writing a made-up one of that size when `megabytes` is given. Set `BIG5`
//! for Big5 text with `|` between the fields.
use fastedit_core::table::*;
use fastedit_core::{source::open_shared, Enc, Snapshot, Source};
use std::io::{self, Write};
use std::{path::Path, sync::atomic::AtomicBool, sync::Arc, time::Instant};

fn generate(path: &Path, bytes: u64, enc: Enc, delimiter: char) -> io::Result<()> {
    let mut out = io::BufWriter::new(std::fs::File::create(path)?);
    let names = ["王大明", "許功蓋", "李育成", "Chen, A.", "張三"];
    let (mut written, mut i) = (0u64, 0u64);
    while written < bytes {
        let memo = if i % 50 == 0 { "\"note, with \"\"quotes\"\"\nand a second line\"" } else { "ordinary remark" };
        let line = [
            format!("{i:010}"),
            format!("{:016}", i.wrapping_mul(7_919) % 1_000_003),
            format!("\"{}\"", names[(i % 5) as usize]),
            format!("{}{}.{:02}", if i % 7 == 0 { "-" } else { "" }, i * 31 % 9_999_999, i % 100),
            format!("2024-{:02}-{:02}", i % 12 + 1, i % 28 + 1),
            memo.into(),
        ]
        .join(&delimiter.to_string())
            + "\r\n";
        let line = enc.encode(&line).map_err(|_| io::Error::from(io::ErrorKind::InvalidData))?;
        out.write_all(&line)?;
        written += line.len() as u64;
        i += 1;
    }
    out.flush()
}

fn main() -> io::Result<()> {
    let mut args = std::env::args().skip(1);
    let path = args.next().expect("file");
    let path = Path::new(&path);
    let (enc, delimiter) = if std::env::var_os("BIG5").is_some() { (Enc::Big5, '|') } else { (Enc::Utf8, ',') };
    if let Some(mb) = args.next() {
        generate(path, mb.parse::<u64>().expect("megabytes") << 20, enc, delimiter)?;
    }
    let file = open_shared(path)?;
    let len = file.metadata()?.len();
    let snap = Snapshot::from_source(Source::from_file(path, file, len, Arc::new(|| {})), enc);
    let mb = len as f64 / 1e6;
    let time = |name: &str, f: &mut dyn FnMut() -> String| {
        let t = Instant::now();
        let note = f();
        let s = t.elapsed().as_secs_f64();
        println!("{name:<30}{:>9.1} ms{:>8.0} MB/s  {note}", s * 1e3, mb / s);
    };
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get());
    let cancel = AtomicBool::new(false);
    let job = Job { threads, cancel: &cancel, progress: &|_| {} };
    println!("{mb:.0} MB, {threads} threads");

    time("detect", &mut || format!("{:?}", detect(&snap).unwrap()));
    let table = Table::new(snap.clone(), delimiter, false, Limits::default())?;
    let started = Instant::now();
    let head = std::cell::OnceCell::new();
    time("index", &mut || {
        let ended = table.build(&cancel, &|_| {
            head.get_or_init(|| started.elapsed());
        });
        format!("{:?}, {} rows, first rows after {:?}", ended.unwrap(), table.rows(), head.get())
    });
    let all = || Rows::Range(0..table.rows());
    time("10,000 scattered rows", &mut || {
        for i in 0..10_000 {
            table.text(i * 7_919 % table.rows(), 3).unwrap();
        }
        String::new()
    });
    let mut found = Vec::new();
    time("filter: contains", &mut || {
        let f = Filter::Cell(2, Test::Contains("功".into()));
        found = filter(&table, all(), &f, &job).unwrap().unwrap().rows;
        format!("{} rows", found.len())
    });
    time("filter: number and date", &mut || {
        let f = Filter::All(vec![
            Filter::Cell(3, Test::Greater("0".into())),
            Filter::Cell(4, Test::DateBetween(Some("2024-03-01".into()), Some("2024-03-31".into()))),
        ]);
        format!("{} rows", filter(&table, all(), &f, &job).unwrap().unwrap().rows.len())
    });
    time("statistics: amount", &mut || {
        let s = column_stats(&table, all(), &[3], 100_000, &job).unwrap().unwrap().remove(0);
        format!("sum {:?}, distinct {} exact {}", s.sum, s.distinct, s.exact)
    });
    time("statistics: all six columns", &mut || {
        column_stats(&table, all(), &[0, 1, 2, 3, 4, 5], 100_000, &job).unwrap().unwrap();
        String::new()
    });
    time("duplicates: account", &mut || match duplicates(&table, all(), &[1], 1 << 30, &job) {
        Ok(d) => format!("{} groups", d.unwrap().groups.len()),
        Err(e) => e.to_string(),
    });
    let keys = [
        SortKey { column: 4, descending: false, as_text: false },
        SortKey { column: 3, descending: true, as_text: false },
    ];
    time("sort: date, amount", &mut || match sort(&table, all(), &keys, 1 << 30, &job) {
        Ok(rows) => format!("{} rows", rows.unwrap().len()),
        Err(e) => e.to_string(),
    });
    let options = Export { cols: None, header: None, delimiter: '\t', guard_formulas: true, bom: false };
    time("export everything", &mut || {
        format!("{:?}", export(&table, all(), &options, &mut io::sink(), &job).unwrap().unwrap())
    });
    time("export filtered", &mut || {
        format!("{:?}", export(&table, Rows::List(&found), &options, &mut io::sink(), &job).unwrap().unwrap())
    });
    Ok(())
}
