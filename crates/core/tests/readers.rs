//! Page reads of many open files share a few threads, which end when there is no work.
mod support;
use fastedit_core::source::{open_shared, reader_threads, PAGE};
use fastedit_core::{Access, Source};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn many_files_are_all_read_by_few_threads_that_then_end() {
    const FILES: usize = 60;
    let arrived = Arc::new(AtomicUsize::new(0));
    let mut open = vec![];
    for i in 0..FILES {
        let path = support::TempFile::new("readers", &vec![i as u8; 2 * PAGE]);
        let n = arrived.clone();
        let on_page = Arc::new(move || {
            n.fetch_add(1, Ordering::SeqCst);
        });
        let src = Source::from_file(&path, open_shared(&path).unwrap(), 2 * PAGE as u64, on_page);
        open.push((src, path));
    }
    // Open and idle: nothing is running.
    assert_eq!(reader_threads(), 0);
    for (src, _) in &open {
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
    for (i, (src, _)) in open.iter().enumerate() {
        for page in 0..2 {
            assert_eq!(src.chunk(page * PAGE as u64, Access::Cached).expect("cached")[0], i as u8);
        }
    }
    while reader_threads() > 0 {
        assert!(start.elapsed() < Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(50));
    }
}
