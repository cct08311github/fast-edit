use std::sync::mpsc;
use std::time::{Duration, Instant};

/// An elapsed-time assertion alone would never run if the worker hung.
pub fn within<T: Send + 'static>(limit: Duration, task: impl FnOnce() -> T + Send + 'static) -> T {
    let (send, receive) = mpsc::sync_channel(1);
    let start = Instant::now();
    let worker = std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(task));
        let _ = send.send(result);
    });
    let result = receive.recv_timeout(limit.saturating_sub(start.elapsed()))
        .unwrap_or_else(|e| panic!("worker did not finish within {limit:?}: {e}"));
    worker.join().unwrap();
    result.unwrap_or_else(|failure| std::panic::resume_unwind(failure))
}
