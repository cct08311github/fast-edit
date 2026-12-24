//! `cargo run --release --example syntax_speed`: colouring speed on made-up text.
use fastedit_core::syntax::{lex, matching, Cache, Lang, State};
use fastedit_core::{Access, Document, EditKind, Enc, Snapshot, Source};
use std::{sync::atomic::AtomicBool, time::Instant};

const SAMPLES: [(Lang, &str); 8] = [
    (Lang::PlSql, "  select count(*) into v_total from orders o where o.id = :id and o.note <> 'x''y'; -- check\n"),
    (Lang::TSql, "SELECT TOP 10 [order id], @total = SUM(amount) FROM dbo.orders WITH (NOLOCK) /* c */\n"),
    (Lang::CSharp, "    var text = $\"total {items.Count:N0}\"; // shown to the user\n"),
    (Lang::JavaScript, "const total = items.reduce((a, b) => a + b.price * 1.05, 0); if (/^\\d+$/.test(s)) {}\n"),
    (Lang::Python, "    result = [f\"{name!r}: {value}\" for name, value in data.items() if value]  # keep\n"),
    (Lang::Json, "  {\"id\": 12345, \"name\": \"sample\", \"tags\": [\"a\", \"b\"], \"ok\": true},\n"),
    (Lang::Xml, "  <item id=\"42\" kind=\"sample\"><name>text &amp; more</name></item>\n"),
    (Lang::Log, "2024-01-02 10:11:12.345 INFO [worker-3] request 4711 took 12 ms \"ok\"\n"),
];

fn report(name: &str, bytes: usize, start: Instant) {
    let s = start.elapsed().as_secs_f64();
    println!("{name:<34}{:>8.1} MB{:>9.1} ms{:>9.0} MB/s", bytes as f64 / 1e6, s * 1e3, bytes as f64 / 1e6 / s);
}

fn main() {
    // Rows are decoded beforehand; what is timed is the colouring alone. The best of
    // many short runs, so that other work on the machine matters less.
    for (lang, line) in SAMPLES {
        let text: Vec<u16> = line.trim_end().encode_utf16().collect();
        let rows = 100_000 / line.len();
        let (mut state, mut spans) = (State::default(), vec![]);
        let (mut best, mut all) = (f64::MAX, 0.0);
        for _ in 0..200 {
            let start = Instant::now();
            for _ in 0..rows {
                state = lex(lang, state, &text, &[], true, Some(&mut spans));
            }
            let s = start.elapsed().as_secs_f64();
            (best, all) = (best.min(s), all + s);
        }
        let mb = (rows * line.len()) as f64 / 1e6;
        println!("{:<34}{:>9.0} MB/s best{:>9.0} MB/s mean", lang.syntax().name, mb / best, mb * 200.0 / all);
    }

    // One very long line, plain and nasty, as the background pass sees it: decoding
    // and saving states included. 200 KB many times for the speed, then 100 MB once.
    let no = AtomicBool::new(false);
    for (name, lang, unit) in [
        ("long line, JavaScript", Lang::JavaScript, "a = 'x' + b[1]; "),
        ("long line, open quotes", Lang::Markdown, "[*a `` "),
        ("long line, nesting", Lang::JavaScript, "`${"),
        ("long line, CSS colons", Lang::Css, "a{a:a:"),
    ] {
        let time = |size: usize| {
            let bytes = unit.repeat(size / unit.len()).into_bytes();
            let snap = Snapshot::from_source(Source::from_bytes(bytes, Enc::Utf8), Enc::Utf8);
            let start = Instant::now();
            Cache::new(lang, 0).advance(&snap, u64::MAX, &no).unwrap();
            start.elapsed().as_secs_f64()
        };
        let best = (0..300).map(|_| time(200_000)).fold(f64::MAX, f64::min);
        println!("{name:<34}{:>9.0} MB/s best{:>9.2} s for 100 MB", 0.2 / best, time(100_000_000));
    }

    // A large SQL script: first pass, an edit at the top, a bracket across it all.
    let body = SAMPLES[0].1.repeat(200_000_000 / SAMPLES[0].1.len());
    let text = format!("(\n{body})\n").into_bytes();
    let len = text.len();
    let mut doc = Document::new(Snapshot::from_source(Source::from_bytes(text, Enc::Utf8), Enc::Utf8));
    doc.index_ready();
    let mut cache = Cache::new(Lang::PlSql, 0);
    let start = Instant::now();
    cache.advance(doc.snapshot(), u64::MAX, &no).unwrap();
    report("200 MB script, saved states", len, start);
    println!("{:<34}{:>8}", "states kept", cache.marks());
    let start = Instant::now();
    for i in 0..1000 {
        doc.edit(2 + i, 2 + i, b"x", 2 + i, EditKind::Typing);
        cache.edit(doc.revision(), 2 + i, 2 + i, 3 + i);
        cache.advance(doc.snapshot(), 64 * 1024, &no).unwrap();
        cache.state_at(doc.snapshot(), 32 * 1024, Access::Cached).unwrap();
    }
    println!("{:<34}{:>8.3} ms each", "1000 edits, screen recoloured", start.elapsed().as_secs_f64());
    cache.advance(doc.snapshot(), u64::MAX, &no).unwrap();
    let start = Instant::now();
    let end = doc.snapshot().len() - 2;
    let found = matching(&cache, doc.snapshot(), end, u64::MAX, &no).unwrap();
    println!("{:<34}{:>8.1} ms  {found:?}", "bracket across 200 MB", start.elapsed().as_secs_f64() * 1e3);
}
