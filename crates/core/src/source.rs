//! Read-only byte sources: whole-in-memory for small files, paged for big ones.
//!
//! Files are never memory mapped: a mapping faults the whole process when a
//! network share drops, and it blocks other programs from truncating the file.
use crate::encoding::Enc;
use crate::pool::Pool;
use crate::watchplan;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::{Duration, Instant};

pub const PAGE: usize = 256 * 1024;
/// Files up to this size are loaded completely, so nobody can change them under us.
pub const SMALL_FILE: u64 = 256 * 1024 * 1024;
const CACHE_PAGES: usize = 96;
const RETRY: Duration = Duration::from_secs(1);
/// The longest one indexing job waits for the screen's pages.
const YIELD_LIMIT: Duration = Duration::from_secs(1);

/// Threads reading pages for the screen: at most this many for one drive or share, and
/// this many in all, however many files are open.
const READERS_EACH: usize = 4;
const READERS: usize = 32;
/// Of those, threads that network shares never take.
const LOCAL_READERS: usize = 8;
const LINGER: Duration = Duration::from_secs(2);

fn readers() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(|| Pool::new(READERS_EACH, READERS, LINGER).keeping_for_local(LOCAL_READERS))
}
/// How many such threads there are now.
pub fn reader_threads() -> usize {
    readers().threads()
}

/// Tries again for pages no thread could be started for.
pub fn kick_readers() {
    readers().kick();
}

/// Whether a read may wait for the disk. The UI thread always uses `Cached`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Access {
    Cached,
    Block,
}

/// A slice of shared bytes.
#[derive(Clone)]
pub struct Chunk {
    data: Arc<Vec<u8>>,
    start: usize,
    end: usize,
}
impl std::ops::Deref for Chunk {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.data[self.start..self.end]
    }
}

/// Newlines before each page. 8 bytes per 256 KB, so 64 KB for a 2 GB file.
pub struct LineIndex {
    before: Vec<u64>,
    pub total: u64,
}

struct PageCache {
    map: HashMap<u64, (Arc<Vec<u8>>, u64)>,
    clock: u64,
    pending: HashSet<u64>,
    failed: HashMap<u64, Instant>,
}

struct Pager {
    path: PathBuf,
    /// What the file looked like when it was opened.
    was: Option<Identity>,
    file: RwLock<Option<Arc<File>>>,
    cache: Mutex<PageCache>,
    group: String,
    /// For the readers, so that dropping the source ends what is asked for it.
    me: Weak<Source>,
    on_page: Arc<dyn Fn() + Send + Sync>,
}

type Identity = (u64, std::time::SystemTime, Option<std::time::SystemTime>);
fn identity(f: &File) -> Option<Identity> {
    let m = f.metadata().ok()?;
    Some((m.len(), m.modified().ok()?, m.created().ok()))
}

pub struct Source {
    len: u64,
    mem: OnceLock<Arc<Vec<u8>>>,
    pager: Option<Pager>,
    index: OnceLock<LineIndex>,
    failures: AtomicU64,
    /// Lowest offset found not to be UTF-8 while indexing, or `u64::MAX`.
    not_utf8: AtomicU64,
}

/// Opens for reading while letting every other program read, write, rename and delete.
pub fn open_shared(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // SECURITY_IDENTIFICATION: whoever answers may learn who asks, but not act as them.
        return std::fs::OpenOptions::new().read(true).share_mode(1 | 2 | 4).security_qos_flags(1 << 16).open(path);
    }
    #[cfg(not(windows))]
    File::open(path)
}

pub fn read_full_at(file: &File, mut off: u64, mut buf: &mut [u8]) -> io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(file, buf, off);
        #[cfg(not(windows))]
        let n = std::os::unix::fs::FileExt::read_at(file, buf, off);
        match n {
            Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => {
                off += n as u64;
                buf = &mut buf[n..];
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Checks one block, ignoring the lines cut by its edges.
fn first_not_utf8(b: &[u8], first: bool, last: bool) -> Option<usize> {
    let mut i = encoding_rs::Encoding::ascii_valid_up_to(b);
    if i == b.len() {
        return None;
    }
    let mut end = b.len();
    if !first {
        i = i.max(memchr::memchr(b'\n', b)? + 1);
    }
    if !last {
        end = memchr::memrchr(b'\n', b)?;
    }
    if i >= end {
        return None;
    }
    let ok = encoding_rs::Encoding::utf8_valid_up_to(&b[i..end]);
    (i + ok < end).then_some(i + ok)
}

impl Source {
    pub fn from_bytes(bytes: Vec<u8>, enc: Enc) -> Arc<Source> {
        let s = Source {
            len: bytes.len() as u64,
            mem: OnceLock::new(),
            pager: None,
            index: OnceLock::new(),
            failures: AtomicU64::new(0),
            not_utf8: AtomicU64::new(u64::MAX),
        };
        let _ = s.mem.set(Arc::new(bytes));
        let s = Arc::new(s);
        s.build_index(enc, 1, &AtomicBool::new(false), &|_| {});
        s
    }

    /// `len` is fixed here: bytes appended later belong to a new source.
    /// `on_page` runs on a reader thread whenever a requested page arrives or fails.
    pub fn from_file(
        path: &Path,
        file: File,
        len: u64,
        on_page: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Source> {
        Arc::new_cyclic(|me| Source {
            len,
            mem: OnceLock::new(),
            pager: Some(Pager {
                path: path.to_owned(),
                was: identity(&file),
                file: RwLock::new(Some(Arc::new(file))),
                cache: Mutex::new(PageCache {
                    map: HashMap::new(),
                    clock: 0,
                    pending: HashSet::new(),
                    failed: HashMap::new(),
                }),
                group: watchplan::group(&path.to_string_lossy()),
                me: me.clone(),
                on_page,
            }),
            index: OnceLock::new(),
            failures: AtomicU64::new(0),
            not_utf8: AtomicU64::new(u64::MAX),
        })
    }

    /// Hands a page to the readers.
    fn request(&self, p: &Pager, page: u64) {
        let (me, on_page) = (p.me.clone(), p.on_page.clone());
        let asked = readers().submit(&p.group, 0, move || {
            let Some(src) = me.upgrade() else { return };
            src.load_page(page);
            drop(src);
            on_page();
        });
        // No thread to be had: it counts as a failed read, and is asked for again.
        if asked.is_err() {
            let mut c = p.cache.lock().unwrap();
            c.pending.remove(&page);
            c.failed.insert(page, Instant::now());
        }
    }

    pub fn len(&self) -> u64 {
        self.len
    }
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
    pub fn index(&self) -> Option<&LineIndex> {
        self.index.get()
    }
    pub fn in_memory(&self) -> bool {
        self.mem.get().is_some()
    }
    pub fn read_failures(&self) -> u64 {
        self.failures.load(Ordering::Relaxed)
    }
    /// Where indexing as UTF-8 met bytes that are not UTF-8.
    pub fn not_utf8(&self) -> Option<u64> {
        Some(self.not_utf8.load(Ordering::Relaxed)).filter(|&o| o != u64::MAX)
    }
    /// Bytes held by the page cache.
    pub fn cached_bytes(&self) -> usize {
        self.pager.as_ref().map_or(0, |p| p.cache.lock().unwrap().map.values().map(|v| v.0.capacity()).sum())
    }
    /// Whether a requested page is still on its way.
    #[cfg(feature = "bench")]
    pub fn reading(&self) -> bool {
        self.pager.as_ref().is_some_and(|p| !p.cache.lock().unwrap().pending.is_empty())
    }
    /// Empties the page cache; pages are read again when wanted.
    pub fn drop_pages(&self) {
        if let Some(p) = &self.pager {
            p.cache.lock().unwrap().map = HashMap::new();
        }
    }
    fn page_len(&self, page: u64) -> usize {
        (self.len - page * PAGE as u64).min(PAGE as u64) as usize
    }

    fn load_page(&self, page: u64) -> Option<Arc<Vec<u8>>> {
        let p = self.pager.as_ref()?;
        let mut buf = vec![0; self.page_len(page)];
        let res = self.read_at(page * PAGE as u64, &mut buf);
        let mut c = p.cache.lock().unwrap();
        c.pending.remove(&page);
        if res.is_err() {
            c.failed.insert(page, Instant::now());
            return None;
        }
        c.failed.remove(&page);
        c.clock += 1;
        let clock = c.clock;
        let data = Arc::new(buf);
        c.map.insert(page, (data.clone(), clock));
        if c.map.len() > CACHE_PAGES {
            if let Some(old) = c.map.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| *k) {
                c.map.remove(&old);
            }
        }
        Some(data)
    }

    /// The bytes from `off` to the end of its page. `Cached` asks a reader thread
    /// for a missing page and returns `None` at once.
    pub fn chunk(&self, off: u64, access: Access) -> Option<Chunk> {
        debug_assert!(off < self.len);
        if let Some(m) = self.mem.get() {
            return Some(Chunk { data: m.clone(), start: off as usize, end: m.len() });
        }
        let p = self.pager.as_ref()?;
        let page = off / PAGE as u64;
        let start = (off % PAGE as u64) as usize;
        let mut c = p.cache.lock().unwrap();
        c.clock += 1;
        let clock = c.clock;
        if let Some(e) = c.map.get_mut(&page) {
            e.1 = clock;
            return Some(Chunk { data: e.0.clone(), start, end: e.0.len() });
        }
        if access == Access::Block {
            drop(c);
            let data = self.load_page(page)?;
            return Some(Chunk { start, end: data.len(), data });
        }
        let waiting = c.failed.get(&page).is_some_and(|t| t.elapsed() < RETRY);
        if !waiting && c.pending.insert(page) {
            drop(c);
            self.request(p, page);
        }
        None
    }

    /// Blocking read that bypasses the page cache, for background scans.
    pub fn read_at(&self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        // A source is a fixed prefix, even if its handle can also see
        // appended log lines or the integrity record of a private copy.
        if off > self.len || buf.len() as u64 > self.len - off {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if let Some(m) = self.mem.get() {
            let o = off as usize;
            buf.copy_from_slice(&m[o..o + buf.len()]);
            return Ok(());
        }
        let p = self.pager.as_ref().ok_or(io::ErrorKind::NotFound)?;
        let file = p.file.read().unwrap().clone().ok_or(io::ErrorKind::NotFound)?;
        let Err(e) = read_full_at(&file, off, buf) else { return Ok(()) };
        self.failures.fetch_add(1, Ordering::Relaxed);
        // A handle to a share is dead after a disconnect. Reopen only if it is
        // plainly the same file.
        if e.kind() != io::ErrorKind::UnexpectedEof {
            if let Ok(f) = open_shared(&p.path) {
                let same = p.was.is_some() && identity(&f) == p.was;
                if same && read_full_at(&f, off, buf).is_ok() {
                    *p.file.write().unwrap() = Some(Arc::new(f));
                    return Ok(());
                }
            }
        }
        Err(e)
    }

    /// Reads everything into memory. Call from a background thread.
    pub fn load_all(&self, cancel: &AtomicBool) -> io::Result<()> {
        if self.in_memory() {
            return Ok(());
        }
        let mut v = vec![0; self.len as usize];
        for (i, part) in v.chunks_mut(4 * PAGE).enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.read_at((i * 4 * PAGE) as u64, part)?;
        }
        let _ = self.mem.set(Arc::new(v));
        if let Some(p) = &self.pager {
            p.cache.lock().unwrap().map.clear();
            // Let go of the file, so nothing of ours stands in the way of replacing it.
            *p.file.write().unwrap() = None;
        }
        Ok(())
    }

    // Background scans must not queue their reads ahead of a page the screen is waiting for.
    fn yield_to_screen(&self, cancel: &AtomicBool) {
        let Some(p) = &self.pager else { return };
        let start = Instant::now();
        while !self.in_memory() && !cancel.load(Ordering::Relaxed) && start.elapsed() < YIELD_LIMIT {
            // A statement of its own, so the lock is gone before sleeping.
            let idle = p.cache.lock().unwrap().pending.is_empty();
            if idle {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Counts newlines per page on `threads` threads. Returns false if cancelled or unreadable.
    pub fn build_index(
        &self,
        enc: Enc,
        threads: usize,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Sync),
    ) -> bool {
        const PER_JOB: usize = 16;
        let pages = self.len.div_ceil(PAGE as u64) as usize;
        let counts: Vec<AtomicU64> = (0..pages).map(|_| AtomicU64::new(0)).collect();
        let next = AtomicUsize::new(0);
        let ok = AtomicBool::new(true);
        std::thread::scope(|s| {
            let work = || {
                let mut buf = vec![0; (PER_JOB * PAGE).min(self.len as usize)];
                loop {
                    let first = next.fetch_add(PER_JOB, Ordering::Relaxed);
                    if first >= pages {
                        return;
                    }
                    let off = (first * PAGE) as u64;
                    let n = (self.len - off).min((PER_JOB * PAGE) as u64) as usize;
                    self.yield_to_screen(cancel);
                    if cancel.load(Ordering::Relaxed) || self.read_at(off, &mut buf[..n]).is_err() {
                        ok.store(false, Ordering::Relaxed);
                        return;
                    }
                    if enc == Enc::Utf8 {
                        if let Some(i) = first_not_utf8(&buf[..n], off == 0, off + n as u64 == self.len) {
                            self.not_utf8.fetch_min(off + i as u64, Ordering::Relaxed);
                        }
                    }
                    for (i, page) in buf[..n].chunks(PAGE).enumerate() {
                        counts[first + i].store(enc.count_newlines(page), Ordering::Relaxed);
                    }
                    progress(off + n as u64);
                }
            };
            for _ in 1..threads.max(1) {
                // Without one, this thread does that share of the work too.
                let _ = std::thread::Builder::new().spawn_scoped(s, work);
            }
            work();
        });
        if !ok.load(Ordering::Relaxed) {
            return false;
        }
        let _ = self.index.set(LineIndex::from_counts(counts.into_iter().map(|c| c.into_inner())));
        true
    }

    /// Newlines in `[0, off)`, or `None` if the index or the page is not there yet.
    pub fn newlines_before(&self, off: u64, enc: Enc, access: Access) -> Option<u64> {
        let ix = self.index.get()?;
        if off >= self.len {
            return Some(ix.total);
        }
        let page = off / PAGE as u64;
        let inside = (off % PAGE as u64) as usize;
        let base = ix.before[page as usize];
        if inside == 0 {
            return Some(base);
        }
        let c = self.chunk(page * PAGE as u64, access)?;
        Some(base + enc.count_newlines(&c[..inside]))
    }

    /// Offset just past newline number `n` (counted from 1).
    pub fn after_newline(&self, n: u64, enc: Enc, access: Access) -> Option<u64> {
        let ix = self.index.get()?;
        if n == 0 || n > ix.total {
            return None;
        }
        let page = ix.before.partition_point(|&b| b < n) - 1;
        let start = (page * PAGE) as u64;
        let c = self.chunk(start, access)?;
        let c = &c[..c.len().min(PAGE)];
        // A file that changed after it was counted may have fewer lines here; stay in bounds.
        Some(start + enc.after_nth_newline(c, n - ix.before[page]).unwrap_or(c.len()) as u64)
    }
}

impl LineIndex {
    pub fn from_counts(counts: impl Iterator<Item = u64>) -> LineIndex {
        let mut total = 0;
        let mut before: Vec<u64> = counts
            .map(|c| {
                total += c;
                total - c
            })
            .collect();
        before.shrink_to_fit();
        LineIndex { before, total }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A paged source over a temporary file, removed again on drop.
    struct Temp {
        src: Arc<Source>,
        path: PathBuf,
        lines: u64,
    }
    impl Temp {
        fn new(name: &str, len: usize) -> Temp {
            let path = std::env::temp_dir().join(format!("fastedit-source-{}-{name}.tmp", std::process::id()));
            let bytes: Vec<u8> = (0..len).map(|i| if i % 37 == 36 { b'\n' } else { b'a' }).collect();
            std::fs::write(&path, &bytes).unwrap();
            let src = Source::from_file(&path, open_shared(&path).unwrap(), len as u64, Arc::new(|| {}));
            Temp { src, path, lines: (len / 37) as u64 }
        }
        fn pending(&self) -> std::sync::MutexGuard<'_, PageCache> {
            self.src.pager.as_ref().unwrap().cache.lock().unwrap()
        }
        fn build(&self, cancel: &AtomicBool) -> bool {
            self.src.build_index(Enc::Utf8, 2, cancel, &|_| {})
        }
        fn total(&self) -> u64 {
            self.src.index().unwrap().total
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.path);
        }
    }

    #[test]
    fn reads_cannot_cross_the_fixed_end_or_wrap_around() {
        let t = Temp::new("fixed-end", 8);
        let disk = Source::from_file(&t.path, open_shared(&t.path).unwrap(), 3, Arc::new(|| {}));
        let mem = Source::from_bytes(b"aaa".to_vec(), Enc::Utf8);
        for s in [disk, mem] {
            let mut bytes = [0; 2];
            s.read_at(1, &mut bytes).unwrap();
            assert_eq!(&bytes, b"aa");
            s.read_at(3, &mut []).unwrap();
            for off in [2, 3, u64::MAX] {
                assert_eq!(s.read_at(off, &mut bytes).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            }
        }
    }

    #[test]
    fn indexing_waits_for_a_pending_page() {
        let t = Temp::new("waits", 2 * PAGE);
        t.pending().pending.insert(0);
        let start = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(100));
                t.pending().pending.remove(&0);
            });
            assert!(t.build(&AtomicBool::new(false)));
            assert!(start.elapsed() >= Duration::from_millis(100));
        });
        assert_eq!(t.total(), t.lines);
    }

    #[test]
    fn a_stuck_page_does_not_stop_indexing() {
        let t = Temp::new("stuck", 2 * PAGE);
        t.pending().pending.insert(0);
        let start = Instant::now();
        assert!(t.build(&AtomicBool::new(false)));
        assert!(start.elapsed() >= YIELD_LIMIT);
        assert_eq!(t.total(), t.lines);
    }

    #[test]
    fn cancel_ends_the_wait() {
        let t = Temp::new("cancel", 2 * PAGE);
        t.pending().pending.insert(0);
        let cancel = AtomicBool::new(false);
        let start = Instant::now();
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            assert!(!t.build(&cancel));
        });
        assert!(start.elapsed() < YIELD_LIMIT);
        assert!(t.src.index().is_none());
    }

    #[test]
    fn indexing_while_the_screen_asks_for_pages() {
        // More pages than the cache holds, so requests keep coming.
        let pages = CACHE_PAGES + 16;
        let t = Temp::new("screen", pages * PAGE + 123);
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                let mut page = 0;
                while !done.load(Ordering::Relaxed) {
                    t.src.chunk((page * PAGE) as u64, Access::Cached);
                    page = (page + 7) % pages;
                    std::thread::sleep(Duration::from_millis(1));
                }
            });
            let ok = t.build(&AtomicBool::new(false));
            done.store(true, Ordering::Relaxed);
            assert!(ok);
        });
        assert_eq!(t.total(), t.lines);
        assert_eq!(t.src.read_failures(), 0);
    }
}
