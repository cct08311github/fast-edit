//! Page reads of many open files share a few threads, which end when there is no work.
mod support;
use fastedit_core::source::{open_shared, reader_threads, PAGE};
use fastedit_core::{Access, Source};
use std::io::{Seek, SeekFrom, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, RecvTimeoutError, TryRecvError};
use std::sync::{Arc, Mutex};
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
    assert_eq!(arrived.load(Ordering::SeqCst), 2 * FILES);
    // The reader pool is process-wide. Run these cases here so another
    // test cannot change the idle count or occupy any of the four slots.
    a_truncated_page_notifies_without_publishing_partial_bytes();
    a_queued_read_does_not_keep_its_source_alive();
    while reader_threads() > 0 {
        assert!(start.elapsed() < Duration::from_secs(40));
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn a_truncated_page_notifies_without_publishing_partial_bytes() {
    let path = support::TempFile::new("short", &vec![b'x'; PAGE + 2]);
    let (sent, arrived) = channel();
    let src = Source::from_pinned(&path, open_shared(&path).unwrap(), PAGE as u64 + 2, Arc::new(move || {
        let _ = sent.send(());
    }));
    let mut writer = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    writer.set_len(PAGE as u64 + 1).unwrap();
    let tail = PAGE as u64;
    assert!(src.chunk(tail, Access::Cached).is_none());
    arrived.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(src.read_failures(), 1);
    assert_eq!(src.cached_bytes(), 0);
    assert_eq!(src.chunk(0, Access::Block).unwrap()[0], b'x');
    writer.seek(SeekFrom::End(0)).unwrap();
    writer.write_all(b"y").unwrap();
    assert_eq!(&*src.chunk(tail, Access::Block).unwrap(), b"xy");
    assert_eq!(&*src.chunk(tail, Access::Cached).unwrap(), b"xy");
    assert_eq!(src.read_failures(), 1);
}

fn a_queued_read_does_not_keep_its_source_alive() {
    let path = support::TempFile::new("queued", &vec![7; 4 * PAGE]);
    let (start, started) = channel();
    let (release, wait) = channel::<()>();
    let wait = Mutex::new(wait);
    let busy = Source::from_pinned(&path, open_shared(&path).unwrap(), (4 * PAGE) as u64, Arc::new(move || {
        let _ = start.send(());
        let _ = wait.lock().unwrap().recv();
    }));
    // Occupy this group only, with a separate notification per worker.
    for i in 0..4 {
        assert!(busy.chunk(i * PAGE as u64, Access::Cached).is_none());
        started.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    let (sent, arrived) = channel();
    let queued = Source::from_pinned(&path, open_shared(&path).unwrap(), PAGE as u64, Arc::new(move || {
        let _ = sent.send(());
    }));
    let weak = Arc::downgrade(&queued);
    assert!(queued.chunk(0, Access::Cached).is_none());
    drop(queued);
    assert!(weak.upgrade().is_none());
    // A refused submission would already have dropped the notification.
    assert_eq!(arrived.try_recv(), Err(TryRecvError::Empty));
    drop(release);
    // The closure must have been released. A timeout is not a pass.
    assert_eq!(arrived.recv_timeout(Duration::from_secs(5)), Err(RecvTimeoutError::Disconnected));
}
