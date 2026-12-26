//! Page reads of many open files share a few threads, which end when there is no work.
use fastedit_core::source::{open_shared, reader_threads, PAGE};
use fastedit_core::{Access, Source};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn many_files_are_all_read_by_few_threads_that_then_end() {
    const FILES: usize = 60;
    let dir = std::env::temp_dir();
    let arrived = Arc::new(AtomicUsize::new(0));
    let mut open = vec![];
    for i in 0..FILES {
        let path = dir.join(format!("fastedit-readers-{}-{i}.tmp", std::process::id()));
        std::fs::write(&path, vec![i as u8; 2 * PAGE]).unwrap();
        let n = arrived.clone();
        let on_page = Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
        });
        let src = Source::from_file(&path, open_shared(&path).unwrap(), 2 * PAGE as u64, on_page);
        open.push((path, src));
    }
    // Open and idle: nothing is running.
    assert_eq!(reader_threads(), 0);
    for (_, src) in &open {
        for page in 0..2 {
            assert!(src.chunk(page * PAGE as u64, Access::Cached).is_none());
        }
        assert!(reader_threads() <= 4);
    }
    let start = Instant::now();
    while arrived.load(Ordering::SeqCst) < 2 * FILES {
        assert!(start.elapsed() < Duration::from_secs(20), "a request was lost");
        std::thread::sleep(Duration::from_millis(5));
    }
    for (i, (_, src)) in open.iter().enumerate() {
        for page in 0..2 {
            assert_eq!(src.chunk(page * PAGE as u64, Access::Cached).expect("cached")[0], i as u8);
        }
    }
    while reader_threads() > 0 {
        assert!(start.elapsed() < Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(50));
    }
    for (path, src) in open {
        drop(src);
        let _ = std::fs::remove_file(path);
    }
}
