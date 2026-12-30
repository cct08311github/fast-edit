//! Read-only byte sources: whole-in-memory for small files, paged for big ones.
//!
//! Files are never memory mapped: a mapping faults the whole process when a
//! network share drops, and it blocks other programs from truncating the file.
mod characters;
pub(crate) use characters::CharacterMap;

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

thread_local! {
    static FAILED_LOOKUPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Distinguish an unavailable page from an ordinary in-flight read. A
/// background lookup on the same source cannot change this thread's result.
pub fn cached_read<T>(read: impl FnOnce() -> Option<T>) -> (Option<T>, bool) {
    FAILED_LOOKUPS.with(|n| {
        let before = n.get();
        let value = read();
        let failed = value.is_none() && n.get() != before;
        (value, failed)
    })
}

pub const PAGE: usize = 256 * 1024;
/// Files up to this size are loaded completely, so nobody can change them under us.
pub const SMALL_FILE: u64 = 256 * 1024 * 1024;
const CACHE_PAGES: usize = 96;
// Limit each worker to one MiB of scratch space and one MiB per read
// before another opportunity to yield to a visible page or cancellation.
const PER_JOB: usize = 4;
const BATCH: usize = PER_JOB * PAGE;
const RETRY: Duration = Duration::from_secs(1);
/// Longest wait per worker while the screen's queue stays busy.
const YIELD_LIMIT: Duration = Duration::from_secs(1);

// The length comes from the file. Failed reservations must leave the source
// available to other readers, without publishing an incomplete index.
fn index_slots<T>(count: usize) -> Option<Vec<OnceLock<T>>> {
    let mut slots = Vec::new();
    slots.try_reserve_exact(count).ok()?;
    slots.resize_with(count, OnceLock::new);
    Some(slots)
}

// Claim and stop use a single atomic so a claim cannot race past failure.
// Even a u64::MAX-byte source has far fewer than usize::MAX pages.
#[derive(Default)]
struct IndexJobs(AtomicUsize);

impl IndexJobs {
    fn take(&self, pages: usize) -> Option<usize> {
        self.0.try_update(Ordering::Relaxed, Ordering::Relaxed, |first| {
            (first < pages).then(|| first + PER_JOB)
        }).ok()
    }

    fn fail(&self) {
        self.0.store(usize::MAX, Ordering::Relaxed);
    }

    fn failed(&self) -> bool {
        self.0.load(Ordering::Relaxed) == usize::MAX
    }
}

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
    // Remember the signature even after the first page has left the cache.
    pub(crate) head: [u8; 3],
    pub total: u64,
    /// More than one of CRLF, LF and CR occurred in the source.
    pub mixed: bool,
    /// True when standalone CR is the line separator.
    pub cr_only: bool,
    /// A flattened draft may contain CR as text after its last LF was removed.
    pub(crate) literal_cr: bool,
    /// Whether the first line ending is CRLF. None if the source has no breaks.
    pub first_crlf: Option<bool>,
}

struct PageCache {
    map: HashMap<u64, (Arc<Vec<u8>>, u64)>,
    clock: u64,
    // Captured under the same lock as the lookup, before handing work to a reader.
    generation: u64,
    pending: HashSet<u64>,
    failed: HashMap<u64, Instant>,
}

struct Pager {
    path: PathBuf,
    /// What the file looked like when it was opened.
    was: Option<(Identity, SameFile)>,
    file: RwLock<Option<Arc<File>>>,
    // An index and a later complete buffer must describe the same version.
    scanned: OnceLock<Identity>,
    cache: Mutex<PageCache>,
    group: String,
    /// For the readers, so that dropping the source ends what is asked for it.
    me: Weak<Source>,
    on_page: Arc<dyn Fn() + Send + Sync>,
    #[cfg(test)]
    test_pool: OnceLock<Pool>,
    #[cfg(test)]
    before_read: OnceLock<Box<dyn Fn(u64) -> io::Result<()> + Send + Sync>>,
    #[cfg(feature = "bench")]
    first_tail: OnceLock<[Instant; 3]>,
}

impl Pager {
    /// A late retry must not reinstall a handle after load_all has
    /// retired it, or replace the result of a different successful retry.
    fn reconnected(&self, failed: &Arc<File>, replacement: File) {
        let mut slot = self.file.write().unwrap();
        if slot.as_ref().is_some_and(|f| Arc::ptr_eq(f, failed)) {
            *slot = Some(Arc::new(replacement));
        }
    }
}

type SameFile = Arc<dyn Fn(&File) -> bool + Send + Sync>;

#[derive(Clone, PartialEq)]
struct Identity {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    file: (u64, u64),
}

fn identity(f: &File) -> Option<Identity> {
    let m = f.metadata().ok()?;
    if !m.is_file() {
        return None;
    }
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::MetadataExt;
        (m.dev(), m.ino())
    };
    #[cfg(unix)]
    if file.1 == 0 {
        return None;
    }
    Some(Identity {
        len: m.len(),
        modified: m.modified().ok()?,
        created: m.created().ok(),
        #[cfg(unix)]
        file,
    })
}

// Unique for the lifetime of this process, independent of file names,
// timestamps and the allocator reusing addresses after a source is freed.
fn next_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

pub struct Source {
    id: u64,
    len: u64,
    mem: OnceLock<Arc<Vec<u8>>>,
    pager: Option<Pager>,
    // Reserve the line unit before publishing the associated maps. A
    // byte-oriented index can be reused after a late encoding correction.
    line_unit: OnceLock<Enc>,
    index: OnceLock<LineIndex>,
    characters: OnceLock<CharacterMap>,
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

// Inspect the reopened handle, not the path before opening. A replacement
// FIFO must not block the reader before it can check the file type.
fn reopen(path: &Path) -> io::Result<File> {
    #[cfg(windows)]
    return open_shared(path);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // O_NONBLOCK values from the respective system fcntl headers.
        let nonblock = if cfg!(any(target_vendor = "apple", target_os = "freebsd",
            target_os = "openbsd", target_os = "netbsd", target_os = "dragonfly")) {
            0x4
        } else if cfg!(any(target_os = "linux", target_os = "android")) {
            if cfg!(any(target_arch = "mips64", target_arch = "mips64r6")) { 0x80 }
            else if cfg!(target_arch = "sparc64") { 0x4000 }
            else { 0x800 }
        } else {
            return Err(io::ErrorKind::Unsupported.into());
        };
        std::fs::OpenOptions::new().read(true).custom_flags(nonblock).open(path)
    }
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

/// What checking one block on its own leaves open: a character may be cut at
/// either end. A few bytes per job, however long the lines are.
#[derive(Default)]
struct Utf8Edges {
    /// Leading continuation bytes, at most three, which finish an earlier character.
    head: [u8; 3],
    head_len: u8,
    /// Nothing but those bytes.
    all_head: bool,
    /// First error after them that needs no other block.
    bad: Option<usize>,
    /// The unfinished character at the end.
    tail: [u8; 3],
    tail_len: u8,
    len: usize,
}

impl Utf8Edges {
    fn scan(b: &[u8]) -> Self {
        let head_len = b.iter().take(3).take_while(|&&c| c & 0xC0 == 0x80).count();
        let mut edges = Self { head_len: head_len as u8, all_head: head_len == b.len(), len: b.len(), ..Self::default() };
        edges.head[..head_len].copy_from_slice(&b[..head_len]);
        let rest = &b[head_len..];
        let ok = encoding_rs::Encoding::utf8_valid_up_to(rest);
        if ok < rest.len() {
            let left = &rest[ok..];
            if unfinished(left) {
                edges.tail[..left.len()].copy_from_slice(left);
                edges.tail_len = left.len() as u8;
            } else {
                edges.bad = Some(head_len + ok);
            }
        }
        edges
    }
}

/// The start of a valid character that needs more bytes.
fn unfinished(b: &[u8]) -> bool {
    b.len() < 4 && std::str::from_utf8(b).is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
}

/// Joins the blocks in file order and returns the first offset that is not UTF-8.
fn first_not_utf8(blocks: impl Iterator<Item = Utf8Edges>) -> Option<u64> {
    // The character cut by the last join, and where it starts.
    let (mut cut, mut n, mut from, mut off) = ([0; 4], 0, 0, 0u64);
    for block in blocks {
        let mut used = 0;
        if n != 0 {
            let need: usize = match cut[0] {
                0xF0.. => 4,
                0xE0.. => 3,
                _ => 2,
            };
            used = (need - n).min(block.head_len as usize);
            cut[n..n + used].copy_from_slice(&block.head[..used]);
            n += used;
            if n == need {
                if std::str::from_utf8(&cut[..n]).is_err() {
                    return Some(from);
                }
                n = 0;
            } else if !(block.all_head && unfinished(&cut[..n])) {
                return Some(from);
            }
        }
        if used < block.head_len as usize {
            return Some(off + used as u64);
        }
        if let Some(i) = block.bad {
            return Some(off + i as u64);
        }
        if block.tail_len != 0 {
            n = block.tail_len as usize;
            cut[..n].copy_from_slice(&block.tail[..n]);
            from = off + (block.len - n) as u64;
        }
        off += block.len as u64;
    }
    (n != 0).then_some(from)
}

impl Source {
    pub fn from_bytes(bytes: Vec<u8>, enc: Enc) -> Arc<Source> {
        Self::indexed_bytes(bytes, enc, false)
    }

    pub(crate) fn indexed_bytes(bytes: Vec<u8>, enc: Enc, literal_cr: bool) -> Arc<Source> {
        let s = Self::resident(Arc::new(bytes));
        s.build_index_for(enc, 1, &AtomicBool::new(false), &|_| {}, &s, literal_cr);
        s
    }

    fn resident(bytes: Arc<Vec<u8>>) -> Arc<Source> {
        let s = Source {
            id: next_id(),
            len: bytes.len() as u64,
            mem: OnceLock::new(),
            pager: None,
            line_unit: OnceLock::new(),
            index: OnceLock::new(),
            characters: OnceLock::new(),
            failures: AtomicU64::new(0),
            not_utf8: AtomicU64::new(u64::MAX),
        };
        let _ = s.mem.set(bytes);
        Arc::new(s)
    }

    /// `len` is fixed here: bytes appended later belong to a new source.
    /// `on_page` runs on a reader thread when a submitted read completes.
    /// If submission itself fails, cached_read reports that failure immediately
    /// on the requesting thread without invoking a callback there.
    pub fn from_file(
        path: &Path,
        file: File,
        len: u64,
        on_page: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Source> {
        // Unix provides the device and inode on the handle. Elsewhere a
        // platform-specific check is required to reopen a path safely.
        #[cfg(unix)]
        return Self::from_checked(path, file, len, on_page, |_| true);
        #[cfg(not(unix))]
        Self::from_pinned(path, file, len, on_page)
    }

    /// For ordinary files only. The check must compare the new handle to
    /// the original stable file and volume identifiers captured at open,
    /// returning false if either identity is uncertain. Never compare names
    /// or timestamps alone. A restricted source must use `from_pinned`.
    pub fn from_checked(
        path: &Path,
        file: File,
        len: u64,
        on_page: Arc<dyn Fn() + Send + Sync>,
        same_file: impl Fn(&File) -> bool + Send + Sync + 'static,
    ) -> Arc<Source> {
        let was = identity(&file).map(|id| (id, Arc::new(same_file) as SameFile));
        Self::with_handle(path, file, len, on_page, was)
    }

    /// A private or path-checked handle must never be reopened by name.
    pub fn from_pinned(path: &Path, file: File, len: u64, on_page: Arc<dyn Fn() + Send + Sync>) -> Arc<Source> {
        Self::with_handle(path, file, len, on_page, None)
    }

    fn with_handle(
        path: &Path,
        file: File,
        len: u64,
        on_page: Arc<dyn Fn() + Send + Sync>,
        was: Option<(Identity, SameFile)>,
    ) -> Arc<Source> {
        Arc::new_cyclic(|me| Source {
            id: next_id(),
            len,
            mem: OnceLock::new(),
            pager: Some(Pager {
                path: path.to_owned(),
                was,
                file: RwLock::new(Some(Arc::new(file))),
                scanned: OnceLock::new(),
                cache: Mutex::new(PageCache {
                    map: HashMap::new(),
                    clock: 0,
                    generation: 0,
                    pending: HashSet::new(),
                    failed: HashMap::new(),
                }),
                group: watchplan::group(&path.to_string_lossy()),
                me: me.clone(),
                on_page,
                #[cfg(test)]
                test_pool: OnceLock::new(),
                #[cfg(test)]
                before_read: OnceLock::new(),
                #[cfg(feature = "bench")]
                first_tail: OnceLock::new(),
            }),
            line_unit: OnceLock::new(),
            index: OnceLock::new(),
            characters: OnceLock::new(),
            failures: AtomicU64::new(0),
            not_utf8: AtomicU64::new(u64::MAX),
        })
    }

    /// An in-process identity for comparing the bases of two revisions.
    /// It neither authenticates the underlying file nor goes into a backup.
    pub fn id(&self) -> u64 {
        self.id
    }

    // load_all publishes memory before retiring the handle. If this returns
    // None, callers must consult memory even if it was absent a moment ago.
    fn disk(&self) -> Option<(&Pager, Arc<File>)> {
        let p = self.pager.as_ref().filter(|_| !self.in_memory())?;
        p.file.read().unwrap().clone().map(|f| (p, f))
    }

    /// For background scans only. Do not hold a handle lock during metadata I/O.
    fn scan_version(&self) -> io::Result<Option<Identity>> {
        let Some((_, file)) = self.disk() else { return Ok(None) };
        Ok(Some(identity(&file).ok_or(io::ErrorKind::InvalidData)?))
    }

    fn unchanged(&self, version: &Option<Identity>) -> bool {
        let Some(before) = version else { return self.in_memory() };
        match self.scan_version() {
            Ok(Some(now)) => &now == before,
            // Another complete read may have retired the handle during this scan.
            Ok(None) => self.pager.as_ref().and_then(|p| p.scanned.get()) == Some(before),
            Err(_) => false,
        }
    }

    fn bind_version(&self, version: Option<Identity>) -> bool {
        let Some(version) = version else { return self.in_memory() };
        self.pager.as_ref().is_some_and(|p| p.scanned.get_or_init(|| version.clone()) == &version)
    }

    // A timestamp alone cannot tell that a displayed page changed in place.
    // Clone at most one batch of references and compare outside the cache lock.
    fn agrees_with_view(&self, first: usize, batch: &[u8]) -> bool {
        let Some(p) = &self.pager else { return true };
        let mut cached = [const { None }; PER_JOB];
        {
            let c = p.cache.lock().unwrap();
            if let Some(mem) = self.mem.get() {
                drop(c);
                let at = first * PAGE;
                return mem.get(at..at + batch.len()) == Some(batch);
            }
            for (i, slot) in cached.iter_mut().enumerate() {
                *slot = c.map.get(&((first + i) as u64)).map(|(bytes, _)| bytes.clone());
            }
        }
        batch.chunks(PAGE).zip(cached).all(|(page, seen)| seen.is_none_or(|v| v.as_slice() == page))
    }

    /// Build an independent index over exactly the same bytes. Share immutable
    /// memory or duplicate the held handle. A later read failure can use only
    /// the original identity and check. A pinned source always stays pinned.
    pub fn reinterpret(&self, enc: Enc, cancel: &AtomicBool) -> io::Result<Arc<Source>> {
        self.reindex(enc, cancel, false)
    }

    pub(crate) fn reindex(&self, enc: Enc, cancel: &AtomicBool, literal_cr: bool) -> io::Result<Arc<Source>> {
        let copy = if let Some((p, file)) = self.disk() {
            Self::with_handle(&p.path, file.try_clone()?, self.len, p.on_page.clone(), p.was.clone())
        } else {
            Self::resident(self.mem.get().ok_or(io::ErrorKind::NotFound)?.clone())
        };
        if cancel.load(Ordering::Relaxed) || !copy.build_index_for(enc, 1, cancel, &|_| {}, self, literal_cr) {
            return Err(if cancel.load(Ordering::Relaxed) {
                io::ErrorKind::Interrupted.into()
            } else {
                io::Error::other("無法重新讀取完整檔案")
            });
        }
        Ok(copy)
    }

    /// Hands a page to the readers.
    fn request(&self, p: &Pager, page: u64, generation: u64) {
        let (me, on_page) = (p.me.clone(), p.on_page.clone());
        #[cfg(feature = "bench")]
        let queued = Instant::now();
        let pool = readers();
        #[cfg(test)]
        let pool = p.test_pool.get().unwrap_or(pool);
        let asked = pool.submit(&p.group, 0, move || {
            let Some(src) = me.upgrade() else { return };
            #[cfg(feature = "bench")]
            let started = Instant::now();
            let _loaded = src.load_page(page, generation, Access::Cached).is_some();
            #[cfg(feature = "bench")]
            if _loaded && page + 1 == src.len.div_ceil(PAGE as u64) {
                let _ = src.pager.as_ref().unwrap().first_tail.set([queued, started, Instant::now()]);
            }
            drop(src);
            on_page();
        });
        // No thread to be had: it counts as a failed read, and is asked for again.
        if asked.is_err() {
            let mut c = p.cache.lock().unwrap();
            if c.generation != generation {
                return;
            }
            c.pending.remove(&page);
            if self.in_memory() || c.map.contains_key(&page) {
                return;
            }
            if c.failed.insert(page, Instant::now()).is_none() {
                // Retried lookups already counted the earlier failure.
                FAILED_LOOKUPS.with(|n| n.set(n.get().wrapping_add(1)));
            }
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
    /// Exact multibyte character start at or before pos. Never requests a page.
    pub(crate) fn character_anchor(&self, enc: Enc, pos: u64) -> Option<u64> {
        self.characters.get()?.anchor(enc, pos)
    }
    pub fn in_memory(&self) -> bool {
        self.mem.get().is_some()
    }
    /// A paged share can block on close, even after the document has moved.
    /// Consult only the original group and the published in-memory state.
    pub fn share_group(&self) -> Option<&str> {
        let p = self.pager.as_ref()?;
        (!self.in_memory() && watchplan::is_share(&p.group)).then_some(&p.group)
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
    /// Charge Undo for the source buffers that can stay resident, including reserved
    /// capacity and the line index. Transient indexing and reader jobs are not retained.
    pub(crate) fn retained_bound(&self) -> u64 {
        let pages = self.len.div_ceil(PAGE as u64);
        let prefixes = self.index.get().map_or(pages, |ix| ix.before.capacity() as u64);
        // The inline CharacterMap is already counted by size_of::<Self>().
        let anchors = self.characters.get().map_or(0, |m| m.retained_bound() - size_of::<CharacterMap>() as u64);
        let arc = 2 * size_of::<usize>() as u64;
        let buffer = arc + size_of::<Vec<u8>>() as u64;
        let bytes = if let Some(mem) = self.mem.get() {
            mem.capacity() as u64 + buffer
        } else {
            self.len.min((CACHE_PAGES * PAGE) as u64) + pages.min(CACHE_PAGES as u64) * buffer
        };
        let names = self.pager.as_ref().map_or(0, |p| p.path.capacity() as u64 + p.group.capacity() as u64);
        bytes
            .saturating_add(prefixes * size_of::<u64>() as u64)
            .saturating_add(anchors)
            .saturating_add(size_of::<Self>() as u64 + arc + names)
    }
    /// First successful asynchronous tail-page request: queued, started and available.
    #[cfg(feature = "bench")]
    pub fn first_tail(&self) -> Option<[Instant; 3]> {
        self.pager.as_ref()?.first_tail.get().copied()
    }
    /// Whether a requested page is still on its way.
    #[cfg(feature = "bench")]
    pub fn reading(&self) -> bool {
        self.pager.as_ref().is_some_and(|p| !p.cache.lock().unwrap().pending.is_empty())
    }
    /// Evict cached pages without waiting for disk. Older reads cannot
    /// refill the cache or take ownership of a new request for the same page.
    pub fn drop_pages(&self) {
        if let Some(p) = &self.pager {
            let mut c = p.cache.lock().unwrap();
            c.generation = c.generation.wrapping_add(1);
            c.pending.clear();
            c.failed.clear();
            let pages = std::mem::take(&mut c.map);
            drop(c);
            drop(pages);
        }
    }
    fn page_len(&self, page: u64) -> usize {
        (self.len - page * PAGE as u64).min(PAGE as u64) as usize
    }

    fn load_page(&self, page: u64, generation: u64, access: Access) -> Option<Arc<Vec<u8>>> {
        let p = self.pager.as_ref()?;
        let mut buf = vec![0; self.page_len(page)];
        let res = self.read_at(page * PAGE as u64, &mut buf);
        let mut c = p.cache.lock().unwrap();
        let current = c.generation == generation;
        if access == Access::Cached {
            if !current {
                return None;
            }
            c.pending.remove(&page);
        }
        if let Some(mem) = self.mem.get() {
            // This request started before the full read finished. Prefer
            // the immutable bytes and do not refill an obsolete cache.
            drop(c);
            let start = page as usize * PAGE;
            let end = start + buf.len();
            buf.copy_from_slice(&mem[start..end]);
            return Some(Arc::new(buf));
        }
        if !current {
            // A blocking caller still needs its bytes, independent of caching.
            drop(c);
            return res.ok().map(|_| Arc::new(buf));
        }
        // A parallel reader may already have published this page. Its
        // bytes are now part of the visible document, even if our read failed.
        if let Some((data, _)) = c.map.get(&page) {
            return Some(data.clone());
        }
        if res.is_err() {
            if !c.pending.contains(&page) {
                c.failed.insert(page, Instant::now());
            }
            return None;
        }
        c.failed.remove(&page);
        c.clock += 1;
        let clock = c.clock;
        let data = Arc::new(buf);
        c.map.insert(page, (data.clone(), clock));
        if c.map.len() > CACHE_PAGES {
            if let Some(old) = c.map.iter().min_by_key(|(_, v)| v.1).map(|(k, _)| *k) {
                let evicted = c.map.remove(&old);
                drop(c);
                drop(evicted);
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
        if let Some(m) = self.mem.get() {
            return Some(Chunk { data: m.clone(), start: off as usize, end: m.len() });
        }
        c.clock += 1;
        let clock = c.clock;
        if let Some(e) = c.map.get_mut(&page) {
            e.1 = clock;
            return Some(Chunk { data: e.0.clone(), start, end: e.0.len() });
        }
        let generation = c.generation;
        if access == Access::Block {
            drop(c);
            let data = self.load_page(page, generation, access)?;
            return Some(Chunk { start, end: data.len(), data });
        }
        let waiting = c.failed.get(&page).is_some_and(|t| {
            FAILED_LOOKUPS.with(|n| n.set(n.get().wrapping_add(1)));
            t.elapsed() < RETRY
        });
        if !waiting && c.pending.insert(page) {
            drop(c);
            self.request(p, page, generation);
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
        let Some((p, file)) = self.disk() else {
            let m = self.mem.get().ok_or(io::ErrorKind::NotFound)?;
            let o = off as usize;
            buf.copy_from_slice(&m[o..o + buf.len()]);
            return Ok(());
        };
        #[cfg(test)]
        if let Some(before) = p.before_read.get() {
            before(off)?;
        }
        let Err(e) = read_full_at(&file, off, buf) else { return Ok(()) };
        self.failures.fetch_add(1, Ordering::Relaxed);
        // A handle to a share is dead after a disconnect. Reopen only if it is
        // plainly the same file.
        if let Some((was, same_file)) = p.was.as_ref().filter(|_| e.kind() != io::ErrorKind::UnexpectedEof) {
            if let Ok(f) = reopen(&p.path) {
                if identity(&f).as_ref() == Some(was) && same_file(&f) && read_full_at(&f, off, buf).is_ok() {
                    p.reconnected(&file, f);
                    return Ok(());
                }
            }
        }
        Err(e)
    }

    /// Stream this fixed prefix for a background copy or its verification.
    /// Use one bounded buffer, outside the page cache, and give pending screen
    /// reads priority. No page lock is held while the consumer writes or syncs.
    pub fn scan_blocks(&self, cancel: &AtomicBool, mut consume: impl FnMut(&[u8]) -> io::Result<()>) -> io::Result<()> {
        let check = || {
            if cancel.load(Ordering::Relaxed) { Err(io::Error::from(io::ErrorKind::Interrupted)) } else { Ok(()) }
        };
        check()?;
        let mut buf = vec![0; self.len.min(BATCH as u64) as usize];
        let mut at = 0;
        let mut waiting = None;
        while at < self.len {
            self.yield_to_screen(cancel, &mut waiting);
            check()?;
            let n = (self.len - at).min(buf.len() as u64) as usize;
            self.read_at(at, &mut buf[..n])?;
            check()?;
            consume(&buf[..n])?;
            at += n as u64;
        }
        check()
    }

    /// For immutable inputs only. Metadata checks cannot detect a same-stamp
    /// rewrite of an uncached page. Use load_all_checked for user files.
    pub fn load_all(&self, cancel: &AtomicBool) -> io::Result<()> {
        self.load_all_checked(cancel, |_| Ok(()))
    }

    /// Verify the candidate before making it visible to readers. Do not
    /// hold the page lock across disk I/O or caller-supplied verification.
    pub fn load_all_checked(&self, cancel: &AtomicBool, verify: impl FnOnce(&[u8]) -> io::Result<()>) -> io::Result<()> {
        if let Some(mem) = self.mem.get() {
            return verify(mem);
        }
        let p = self.pager.as_ref().ok_or(io::ErrorKind::NotFound)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let mut v = Vec::new();
        v.try_reserve_exact(self.len as usize).map_err(|_| io::ErrorKind::OutOfMemory)?;
        let version = self.scan_version()?;
        v.resize(self.len as usize, 0);
        let mut waiting = None;
        for (i, part) in v.chunks_mut(BATCH).enumerate() {
            self.yield_to_screen(cancel, &mut waiting);
            if cancel.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            self.read_at((i * BATCH) as u64, part)?;
        }
        verify(&v)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if !self.unchanged(&version) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // A user may have scrolled while this read was in flight. Check
        // the displayed pages too, even with an unchanged file stamp.
        // load_page uses the same lock when deciding what to publish.
        let mut cache = p.cache.lock().unwrap();
        if let Some(mem) = self.mem.get() {
            drop(cache);
            return if mem.as_slice() == v { Ok(()) } else { Err(io::ErrorKind::InvalidData.into()) };
        }
        for (&page, (bytes, _)) in &cache.map {
            let start = page as usize * PAGE;
            if v.get(start..start + bytes.len()) != Some(bytes.as_slice()) {
                return Err(io::ErrorKind::InvalidData.into());
            }
        }
        if !self.bind_version(version) {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // All publishers for this paged source hold its cache lock.
        self.mem.set(Arc::new(v)).map_err(|_| io::ErrorKind::AlreadyExists)?;
        cache.pending.clear();
        cache.failed.clear();
        let pages = std::mem::take(&mut cache.map);
        drop(cache);
        drop(pages);
        // Retire the handle outside both locks. A close can block.
        let retired = p.file.write().unwrap().take();
        drop(retired);
        Ok(())
    }

    // Background scans must not queue their reads ahead of a page the screen is waiting for.
    // Carry the original deadline across batches. A single stuck page must
    // not add a second to every MiB of a backup, copy or index.
    fn yield_to_screen(&self, cancel: &AtomicBool, waiting: &mut Option<Instant>) {
        let Some(p) = &self.pager else { return };
        while !self.in_memory() && !cancel.load(Ordering::Relaxed) {
            // A statement of its own, so the lock is gone before sleeping.
            let idle = p.cache.lock().unwrap().pending.is_empty();
            if idle {
                *waiting = None;
                return;
            }
            if waiting.get_or_insert_with(Instant::now).elapsed() >= YIELD_LIMIT {
                return;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn compatible_lines(&self, enc: Enc) -> bool {
        self.line_unit.get().is_none_or(|&built| built == enc || (built.unit() == 1 && enc.unit() == 1))
    }

    pub(crate) fn line_index(&self, enc: Enc) -> Option<&LineIndex> {
        self.index.get().filter(|_| self.compatible_lines(enc))
    }

    /// Counts newlines per page on `threads` threads.
    /// Incompatible line units or a second multibyte encoding must use
    /// reinterpret. Returns false on incompatibility, cancellation, a
    /// failed index reservation or a read error.
    pub fn build_index(
        &self,
        enc: Enc,
        threads: usize,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Sync),
    ) -> bool {
        self.build_index_for(enc, threads, cancel, progress, self, false)
    }

    fn build_index_for(
        &self,
        enc: Enc,
        threads: usize,
        cancel: &AtomicBool,
        progress: &(dyn Fn(u64) + Sync),
        visible: &Source,
        literal_cr: bool,
    ) -> bool {
        if self.len > i64::MAX as u64 || cancel.load(Ordering::Relaxed) || !self.compatible_lines(enc)
            || (enc.mbcs() && self.characters.get().is_some_and(|map| !map.is_for(enc)))
        {
            return false;
        }
        let pages = self.len.div_ceil(PAGE as u64) as usize;
        let Ok(version) = self.scan_version() else { return false };
        let Some(counts) = index_slots(pages) else { return false };
        let head = OnceLock::new();
        let characters = if enc.mbcs() {
            let Some(scan) = characters::Scan::new(enc, self.len) else { return false };
            Some(scan)
        } else {
            None
        };
        let blocks = if enc == Enc::Utf8 { pages.div_ceil(PER_JOB) } else { 0 };
        let Some(utf8) = index_slots(blocks) else { return false };
        let jobs = IndexJobs::default();
        std::thread::scope(|s| {
            let work = || {
                // Already resident bytes are immutable. Scan them in place instead of copying a job per thread.
                let mem = self.mem.get();
                let mut waiting = None;
                let mut buf = if mem.is_none() { vec![0; self.len.min(BATCH as u64) as usize] } else { Vec::new() };
                while let Some(first) = jobs.take(pages) {
                    let off = (first * PAGE) as u64;
                    let n = (self.len - off).min(BATCH as u64) as usize;
                    visible.yield_to_screen(cancel, &mut waiting);
                    if cancel.load(Ordering::Relaxed) || jobs.failed() {
                        jobs.fail();
                        return;
                    }
                    let bytes = if let Some(source) = mem {
                        &source[off as usize..off as usize + n]
                    } else if self.read_at(off, &mut buf[..n]).is_ok() && visible.agrees_with_view(first, &buf[..n]) {
                        &buf[..n]
                    } else {
                        jobs.fail();
                        return;
                    };
                    if off == 0 {
                        let mut prefix = [0; 3];
                        let n = prefix.len().min(bytes.len());
                        prefix[..n].copy_from_slice(&bytes[..n]);
                        let _ = head.set(prefix);
                    }
                    if enc == Enc::Utf8 {
                        let _ = utf8[first / PER_JOB].set(Utf8Edges::scan(bytes));
                    }
                    for (i, page) in bytes.chunks(PAGE).enumerate() {
                        let page_off = off + (i * PAGE) as u64;
                        let no_breaks = characters.as_ref().is_some_and(|scan| scan.record(page_off, page));
                        let lines = if no_breaks { PageLines::default() } else { PageLines::scan(enc, page) };
                        let _ = counts[first + i].set(lines);
                    }
                    progress(off + n as u64);
                }
            };
            // One worker already runs below. Starting more than one per
            // batch costs time and extra scratch buffers even for tiny files.
            for _ in 1..threads.min(pages.div_ceil(PER_JOB)) {
                // Without one, this thread does that share of the work too.
                let _ = std::thread::Builder::new().spawn_scoped(s, work);
            }
            work();
        });
        if jobs.failed() || cancel.load(Ordering::Relaxed) {
            return false;
        }
        let Some(mut index) = LineIndex::from_pages(&counts) else { return false };
        if literal_cr && index.cr_only {
            // The scan found CR and no LF. No page contains a logical break.
            index.before.fill(0);
            index.total = 0;
            index.cr_only = false;
            index.first_crlf = None;
            index.literal_cr = true;
        }
        index.head = head.into_inner().unwrap_or_default();
        let map = if let Some(scan) = characters {
            let Some(map) = scan.finish() else { return false };
            Some(map)
        } else {
            None
        };
        if cancel.load(Ordering::Relaxed) || !self.unchanged(&version)
            || !visible.bind_version(version.clone()) || !self.bind_version(version)
        {
            return false;
        }
        // Two successful scans may have started with no index. Only the
        // winner and scans with compatible line units can publish results.
        self.line_unit.get_or_init(|| enc);
        if !self.compatible_lines(enc) {
            return false;
        }
        // The byte-based lines may be shared, but a second multibyte
        // encoding must not report success using another decoder's map.
        if let Some(map) = map {
            if !self.characters.get_or_init(|| map).is_for(enc) {
                return false;
            }
        }
        if let Some(at) = first_not_utf8(utf8.into_iter().filter_map(OnceLock::into_inner)) {
            self.not_utf8.store(at, Ordering::Relaxed);
        }
        let _ = self.index.set(index);
        true
    }

    /// Newlines in `[0, off)`, or `None` if the index or the page is not there yet.
    pub fn newlines_before(&self, off: u64, enc: Enc, access: Access) -> Option<u64> {
        let ix = self.line_index(enc)?;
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
        Some(base + enc.count_breaks(&c[..inside], ix.cr_only))
    }

    /// Offset just past newline number `n` (counted from 1).
    pub fn after_newline(&self, n: u64, enc: Enc, access: Access) -> Option<u64> {
        let ix = self.line_index(enc)?;
        if n == 0 || n > ix.total {
            return None;
        }
        let page = ix.before.partition_point(|&b| b < n) - 1;
        let start = (page * PAGE) as u64;
        let c = self.chunk(start, access)?;
        let c = &c[..c.len().min(PAGE)];
        // A file that changed after it was counted may have fewer lines here; stay in bounds.
        Some(start + enc.after_nth_break(c, n - ix.before[page], ix.cr_only).unwrap_or(c.len()) as u64)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Ending {
    Cr,
    Lf,
    CrLf,
}

/// One summary per page, including the two units that could form CRLF across a page or job.
#[derive(Default)]
struct PageLines {
    lf: u32,
    cr_if_no_lf: u32,
    leading_lf: bool,
    trailing_cr: bool,
    first_inside: Option<Ending>,
    mixed_inside: bool,
}

impl PageLines {
    fn scan(enc: Enc, bytes: &[u8]) -> Self {
        let unit = enc.unit();
        // A truncated UTF-16 unit at EOF cannot make a line break.
        let b = &bytes[..bytes.len() / unit * unit];
        if memchr::memchr2(b'\r', b'\n', b).is_none() {
            return Self::default();
        }
        let leading_lf = enc.count_newlines(&b[..unit]) != 0;
        let trailing_cr = enc.count_breaks(&b[b.len() - unit..], true) != 0;
        let body = &b[unit * leading_lf as usize..b.len() - unit * trailing_cr as usize];
        let lf = if memchr::memchr(b'\n', body).is_none() { 0 } else { enc.count_newlines(body) as u32 };
        let mut page = Self { lf: lf + leading_lf as u32, leading_lf, trailing_cr, ..Self::default() };

        if lf == 0 {
            let cr = enc.count_breaks(body, true) as u32;
            page.cr_if_no_lf = cr + trailing_cr as u32;
            page.first_inside = (cr > 0).then_some(Ending::Cr);
        } else if let Some(cr) = enc.after_nth_break(body, 1, true) {
            let lf = enc.after_nth_newline(body, 1).unwrap();
            // Both units occur, so a single unpaired CR or LF proves a mix.
            page.first_inside = Some(if lf == cr + unit {
                Ending::CrLf
            } else if lf < cr {
                Ending::Lf
            } else {
                Ending::Cr
            });
            // Check the full page. A second leading LF or penultimate CR is
            // already known to be unpaired, even when it is at the edge of the body.
            page.mixed_inside = enc.has_unpaired_break(b);
        } else {
            page.first_inside = Some(Ending::Lf);
        }
        page
    }
}

impl LineIndex {
    fn from_pages(counts: &[OnceLock<PageLines>]) -> Option<Self> {
        let mut before = Vec::new();
        before.try_reserve_exact(counts.len()).ok()?;
        let pages = counts.iter().map(|c| c.get().unwrap());
        let (mut first, mut mixed, mut pending_cr) = (None, false, false);
        // Merge in file order, including one empty page to flush a final CR.
        let eof = PageLines::default();
        for page in pages.clone().chain(std::iter::once(&eof)) {
            let boundary = match (pending_cr, page.leading_lf) {
                (true, true) => Some(Ending::CrLf),
                (false, true) => Some(Ending::Lf),
                (true, false) => Some(Ending::Cr),
                (false, false) => None,
            };
            for ending in boundary.into_iter().chain(page.first_inside) {
                mixed |= *first.get_or_insert(ending) != ending;
            }
            mixed |= page.mixed_inside;
            pending_cr = page.trailing_cr;
        }

        let cr_only = !mixed && first == Some(Ending::Cr);
        let counts = pages.map(|p| if cr_only { p.cr_if_no_lf as u64 } else { p.lf as u64 });
        Some(Self { mixed, cr_only, first_crlf: first.map(|e| e == Ending::CrLf), ..Self::from_counts_in(counts, before) })
    }

    /// Builds an LF-only index when only LF counts are known.
    pub fn from_counts(counts: impl Iterator<Item = u64>) -> LineIndex {
        Self::from_counts_in(counts, Vec::new())
    }

    fn from_counts_in(counts: impl Iterator<Item = u64>, mut before: Vec<u64>) -> LineIndex {
        let mut total = 0;
        before.extend(counts.map(|c| {
            total += c;
            total - c
        }));
        LineIndex { before, total, head: [0; 3], mixed: false, cr_only: false, literal_cr: false, first_crlf: (total > 0).then_some(false) }
    }
}

#[cfg(test)]
#[path = "../tests/support/mod.rs"]
pub(crate) mod support;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_index_worker_closes_the_queue_for_its_peers() {
        let jobs = IndexJobs::default();
        let pages = PER_JOB * 8;
        let current = jobs.take(pages).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| {
                assert_eq!(jobs.take(pages), Some(current + PER_JOB));
                jobs.fail();
            });
        });
        assert!(jobs.failed());
        assert_eq!(jobs.take(pages), None);
        assert_eq!(jobs.take(pages), None);
        assert!(jobs.failed());
        let full = IndexJobs::default();
        assert_eq!(full.take(1), Some(0));
        assert_eq!(full.take(1), None);
        assert!(!full.failed());
    }

    #[test]
    fn an_interrupted_multithreaded_index_never_publishes_partial_counts() {
        let t = Temp::new("short-index", 3 * BATCH);
        std::fs::OpenOptions::new().write(true).open(&t.path).unwrap().set_len(BATCH as u64).unwrap();
        assert!(!t.build(&AtomicBool::new(false)));
        assert!(t.src.index().is_none());
        assert!(t.src.read_failures() > 0);
    }

    #[test]
    fn a_cross_page_crlf_and_an_internal_crlf_are_the_same_line_ending() {
        for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Big5] {
            for tail in ["\r\nx\r\ny", "\r\nx\ny"] {
                let mut data = enc.encode(&"a".repeat(PAGE / enc.unit() - 1)).unwrap();
                data.extend(enc.encode(tail).unwrap());
                let s = Source::from_bytes(data, enc);
                let ix = s.index().unwrap();
                assert_eq!((ix.total, ix.first_crlf), (2, Some(true)));
                assert_eq!(ix.mixed, tail == "\r\nx\ny");
                assert_eq!(s.after_newline(1, enc, Access::Block), Some((PAGE + enc.unit()) as u64));
            }
        }
    }

    #[test]
    fn conversion_detects_truncation_after_the_first_complete_block() {
        use crate::convert::{convert, Target};
        let no = AtomicBool::new(false);
        let bytes = 65540;
        let t = Temp::new("short-conversion", bytes);
        let s = crate::Snapshot::from_source(t.src.clone(), Enc::Utf8);
        let target = Target::Encoding { enc: Enc::Utf16Be, bom: true };
        // No header information yet: a different error from a lost second block.
        assert!(convert(&s, target, [0; 3], &mut io::sink(), &no).is_err());
        assert_eq!(t.src.read_failures(), 0);
        assert!(t.build(&no));
        let expected = convert(&s, target, [0; 3], &mut io::sink(), &no).unwrap();
        assert_eq!(expected.bytes, (bytes * 2 + 2) as u64);
        std::fs::OpenOptions::new().write(true).open(&t.path).unwrap().set_len((bytes - 1) as u64).unwrap();
        let mut out = Vec::new();
        assert!(convert(&s, target, [0; 3], &mut out, &no).is_err());
        assert!(out.len() >= 2 * 65536 && (out.len() as u64) < expected.bytes);
        assert!(t.src.read_failures() > 0);
    }

    #[test]
    fn only_a_lookup_of_the_failed_page_counts_as_a_visible_error() {
        let t = Temp::new("visible-read", PAGE + 1);
        let baseline = FAILED_LOOKUPS.with(std::cell::Cell::get);
        let failures = || FAILED_LOOKUPS.with(std::cell::Cell::get).wrapping_sub(baseline);
        let s = &t.src;
        let end = PAGE as u64;
        let file = std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
        file.set_len(end).unwrap();
        assert!(s.chunk(end, Access::Block).is_none());
        assert!(s.read_failures() > 0);
        assert_eq!(failures(), 0);
        assert!(s.chunk(0, Access::Block).is_some());
        assert!(s.chunk(0, Access::Cached).is_some());
        assert_eq!(failures(), 0);
        let (_, failed) = cached_read(|| {
            std::thread::scope(|scope| {
                scope.spawn(|| assert!(cached_read(|| s.chunk(end, Access::Cached)).1));
            });
            None::<()>
        });
        assert!(!failed);
        assert_eq!(failures(), 0);
        let (page, failed) = cached_read(|| s.chunk(end, Access::Cached));
        assert!(page.is_none() && failed);
        assert_eq!(failures(), 1);
        file.set_len(end + 1).unwrap();
        assert!(s.chunk(end, Access::Block).is_some());
        assert!(s.chunk(end, Access::Cached).is_some());
        assert_eq!(failures(), 1);
    }

    /// A paged source over a temporary file, removed again on drop.
    struct Temp {
        src: Arc<Source>,
        path: support::TempFile,
        lines: u64,
    }
    impl Temp {
        fn new(name: &str, len: usize) -> Temp {
            let bytes: Vec<u8> = (0..len).map(|i| if i % 37 == 36 { b'\n' } else { b'a' }).collect();
            let path = support::TempFile::new(name, &bytes);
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

    #[cfg(feature = "bench")]
    #[test]
    fn only_the_first_completed_tail_read_is_timed() {
        let t = Temp::new("tail-timing", PAGE + 3);
        let (sent, recv) = std::sync::mpsc::channel();
        let s = Source::from_file(&t.path, open_shared(&t.path).unwrap(), t.src.len(), Arc::new(move || sent.send(()).unwrap()));
        let read = |at| {
            assert!(s.chunk(at, Access::Cached).is_none());
            recv.recv_timeout(Duration::from_secs(10)).unwrap();
            assert!(s.chunk(at, Access::Cached).is_some());
            s.first_tail()
        };
        assert_eq!(read(0), None);
        let times = read(s.len() - 1).unwrap();
        assert!(times[0] <= times[1] && times[1] <= times[2]);
        s.drop_pages();
        assert_eq!(read(s.len() - 1), Some(times));
    }

    /// Sparse and much longer than a worker's first search block.
    fn counting_source(name: &str, gate: impl Fn(u64) -> io::Result<()> + Send + Sync + 'static) -> Temp {
        let path = support::TempFile::new(name, &[]);
        let len = 64 << 20;
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(len).unwrap();
        let src = Source::from_pinned(&path, open_shared(&path).unwrap(), len, Arc::new(|| {}));
        assert!(src.pager.as_ref().unwrap().before_read.set(Box::new(gate)).is_ok());
        Temp { src, path, lines: 0 }
    }

    #[test]
    fn count_stops_other_ranges_on_io_failure_without_cancelling_the_caller() {
        let reads = Arc::new(AtomicUsize::new(0));
        let observed = reads.clone();
        let t = counting_source("count-failure", move |off| {
            if off == 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            observed.fetch_add(1, Ordering::Relaxed);
            Ok(())
        });
        let snap = crate::Snapshot::from_source(t.src.clone(), Enc::Utf8);
        let q = crate::search::Query::new("missing", Enc::Utf8, true).unwrap();
        let cancel = AtomicBool::new(false);
        assert_eq!(q.count(&snap, 2, &cancel).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(!cancel.load(Ordering::Relaxed));
        assert!(reads.load(Ordering::Relaxed) < 4);
    }

    #[test]
    fn cancel_after_search_has_started_prevents_the_next_read() {
        use std::sync::mpsc;
        let (began, reading) = mpsc::channel();
        let (resume, wait) = mpsc::channel();
        let gate = Mutex::new(wait);
        let t = counting_source("cancel-query", move |off| {
            assert_eq!(off, 0, "extra read after cancellation");
            began.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        });
        let snap = crate::Snapshot::from_source(t.src.clone(), Enc::Utf8);
        let q = crate::search::Query::new("missing", Enc::Utf8, true).unwrap();
        for count in [true, false] {
            let cancel = AtomicBool::new(false);
            std::thread::scope(|scope| {
                let worker = scope.spawn(|| if count { q.count(&snap, 1, &cancel) } else { q.next(&snap, 0, &cancel) });
                reading.recv_timeout(Duration::from_secs(5)).unwrap();
                cancel.store(true, Ordering::Relaxed);
                resume.send(()).unwrap();
                assert_eq!(worker.join().unwrap().unwrap(), None);
            });
        }
    }

    #[test]
    fn background_scan_preserves_every_byte_and_stops_on_error_or_cancel() {
        let t = Temp::new("sequential", (4 << 20) + 17);
        let bytes = std::fs::read(&t.path).unwrap();
        let resident = Source::from_bytes(bytes.clone(), Enc::Utf8);
        for src in [&t.src, &resident] {
            let stop = AtomicBool::new(false);
            let mut copied = Vec::new();
            src.scan_blocks(&stop, |part| {
                assert!(!part.is_empty() && part.len() <= 1 << 20);
                copied.extend_from_slice(part);
                Ok(())
            }).unwrap();
            assert_eq!(copied, bytes);
            let mut calls = 0;
            let error = src.scan_blocks(&stop, |_| {
                calls += 1;
                if calls == 2 { return Err(io::ErrorKind::WriteZero.into()) }
                Ok(())
            }).unwrap_err();
            assert_eq!(calls, 2);
            assert_eq!(error.kind(), io::ErrorKind::WriteZero);
            let cancelled = src.scan_blocks(&stop, |_| {
                assert!(!stop.swap(true, Ordering::Relaxed));
                Ok(())
            });
            assert_eq!(cancelled.unwrap_err().kind(), io::ErrorKind::Interrupted);
            assert_eq!(src.scan_blocks(&stop, |_| panic!()).unwrap_err().kind(), io::ErrorKind::Interrupted);
        }
        assert_eq!(t.src.cached_bytes(), 0);
        let go = AtomicBool::new(false);
        Source::from_bytes(Vec::new(), Enc::Utf8).scan_blocks(&go, |_| panic!()).unwrap();
        std::fs::OpenOptions::new().write(true).open(&t.path).unwrap().set_len(4 << 20).unwrap();
        let mut read = 0;
        let short = t.src.scan_blocks(&go, |part| {
            read += part.len();
            Ok(())
        });
        assert_eq!(short.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(read, 4 << 20);
    }

    #[test]
    fn disk_index_yields_between_small_reads_without_losing_old_job_boundaries() {
        let t = Temp::new("index-batches", (4 << 20) + 13);
        let end = AtomicU64::new(0);
        assert!(t.src.build_index(Enc::Utf8, 1, &AtomicBool::new(false), &|n| {
            let start = end.swap(n, Ordering::Relaxed);
            assert!(n > start && n - start <= 1 << 20);
        }));
        assert_eq!(end.load(Ordering::Relaxed), t.src.len());
        assert_eq!(t.total(), t.lines);
        assert_eq!(t.src.cached_bytes(), 0);
    }

    #[test]
    fn one_batch_indexing_runs_on_the_calling_worker() {
        let t = Temp::new("single-job", PER_JOB * PAGE - 17);
        let caller = std::thread::current().id();
        let end = std::sync::atomic::AtomicU64::new(0);
        assert!(t.src.build_index(Enc::Utf8, 8, &AtomicBool::new(false), &|n| {
            assert_eq!(caller, std::thread::current().id());
            end.store(n, Ordering::Relaxed);
        }));
        assert_eq!(end.load(Ordering::Relaxed), t.src.len());
        assert_eq!(t.total(), t.lines);
    }

    #[test]
    fn reconnect_requires_the_same_file_and_never_reopens_a_pinned_source() {
        let t = Temp::new("reconnect", 128);
        // A write-only handle fails reads like a disconnected share, but
        // the path still names a readable file of the same length and times.
        let failed = || std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
        let test = |src: Arc<Source>, allowed: bool| {
            let pager = src.pager.as_ref().unwrap();
            let original = pager.file.read().unwrap().clone().unwrap();
            let mut out = [0; 4];
            assert_eq!(src.read_at(0, &mut out).is_ok(), allowed);
            assert_eq!(src.read_failures(), 1);
            assert_eq!(Arc::ptr_eq(&original, pager.file.read().unwrap().as_ref().unwrap()), !allowed);
            assert_eq!(out, if allowed { *b"aaaa" } else { [0; 4] });
        };
        test(Source::from_pinned(&t.path, failed(), 128, Arc::new(|| {})), false);
        for allowed in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let src = Source::from_checked(&t.path, failed(), 128, Arc::new(|| {}), move |f| {
                assert_eq!(f.metadata().unwrap().len(), 128);
                seen.fetch_add(1, Ordering::Relaxed);
                allowed
            });
            test(src, allowed);
            assert_eq!(calls.load(Ordering::Relaxed), 1);
        }
        let changed = Source::from_checked(&t.path, failed(), 128, Arc::new(|| {}), |_| true);
        failed().set_len(127).unwrap();
        test(changed, false);
    }

    #[cfg(unix)]
    #[test]
    fn a_replacement_inode_is_not_an_ordinary_reconnection() {
        let old = Temp::new("replaced", 128);
        let new = Temp::new("replacement", 128);
        let failed = || std::fs::OpenOptions::new().write(true).open(&old.path).unwrap();
        let src = Source::from_file(&old.path, failed(), 128, Arc::new(|| {}));
        let mut buf = [0; 3];
        src.read_at(0, &mut buf).unwrap();
        assert_eq!(buf, *b"aaa");
        let other = Source::from_file(&new.path, failed(), 128, Arc::new(|| {}));
        assert!(other.read_at(0, &mut buf).is_err());
        assert_eq!(other.read_failures(), 1);
    }

    #[test]
    fn reinterpret_keeps_the_original_reconnection_policy() {
        let t = Temp::new("reinterpret-reconnect", 128);
        for allowed in [None, Some(false), Some(true)] {
            let file = open_shared(&t.path).unwrap();
            let calls = Arc::new(AtomicUsize::new(0));
            let seen = calls.clone();
            let src = match allowed {
                None => Source::from_pinned(&t.path, file, 128, Arc::new(|| {})),
                Some(same) => Source::from_checked(&t.path, file, 128, Arc::new(|| {}), move |_| {
                    seen.fetch_add(1, Ordering::Relaxed);
                    same
                }),
            };
            let indexed = src.reinterpret(Enc::Big5, &AtomicBool::new(false)).unwrap();
            assert_eq!(calls.load(Ordering::Relaxed), 0);
            let failed = std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
            *indexed.pager.as_ref().unwrap().file.write().unwrap() = Some(Arc::new(failed));
            let mut buf = [0; 3];
            assert_eq!(indexed.read_at(0, &mut buf).is_ok(), allowed == Some(true));
            assert_eq!(calls.load(Ordering::Relaxed), usize::from(allowed.is_some()));
            assert_eq!(buf, if allowed == Some(true) { *b"aaa" } else { [0; 3] });
            assert_eq!(src.read_failures(), 0);
        }
    }

    #[cfg(unix)]
    #[test]
    fn reconnect_does_not_wait_for_a_fifo_writer() {
        let t = Temp::new("reconnect-fifo", 128);
        let path = t.path.with_extension("fifo");
        let failed = std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
        let src = Source::from_file(&path, failed, 128, Arc::new(|| {}));
        let (sent, received) = std::sync::mpsc::channel();
        assert!(std::process::Command::new("mkfifo").arg(&path).status().unwrap().success());
        let reader = std::thread::spawn(move || {
            let _ = sent.send(src.read_at(0, &mut [0; 1]));
        });
        let result = received.recv_timeout(Duration::from_secs(5));
        // Also let the thread exit if a regression has blocked it in open().
        let _writer = result.is_err().then(|| std::fs::OpenOptions::new().read(true).write(true).open(&path).unwrap());
        reader.join().unwrap();
        std::fs::remove_file(&path).unwrap();
        assert!(result.unwrap().is_err());
    }

    #[test]
    fn a_late_retry_and_page_cannot_revive_a_fully_buffered_file() {
        let t = Temp::new("late-page", PAGE + 19);
        let pager = t.src.pager.as_ref().unwrap();
        let first = pager.file.read().unwrap().clone().unwrap();
        pager.reconnected(&first, open_shared(&t.path).unwrap());
        let second = pager.file.read().unwrap().clone().unwrap();
        assert!(!Arc::ptr_eq(&first, &second));
        pager.reconnected(&first, open_shared(&t.path).unwrap());
        assert!(Arc::ptr_eq(&second, pager.file.read().unwrap().as_ref().unwrap()));
        let generation = t.pending().generation;
        t.pending().pending.insert(1);
        t.pending().failed.insert(0, Instant::now());
        t.src.load_all(&AtomicBool::new(false)).unwrap();
        assert!(t.pending().pending.is_empty());
        assert!(t.pending().failed.is_empty());
        std::fs::write(&t.path, b"changed").unwrap();
        pager.reconnected(&second, open_shared(&t.path).unwrap());
        assert!(pager.file.read().unwrap().is_none());
        let last = t.src.load_page(1, generation, Access::Cached).unwrap();
        assert_eq!(&last[..], &t.src.mem.get().unwrap()[PAGE..]);
        assert_eq!(last.len(), 19);
        assert!(t.pending().pending.is_empty());
        assert_eq!(t.src.cached_bytes(), 0);
        assert_eq!(t.src.read_failures(), 0);
    }

    #[test]
    fn failed_cancelled_and_impossible_full_loads_leave_the_pager_intact() {
        let t = Temp::new("verify-before-publish", 77);
        let cancel = AtomicBool::new(false);
        let checked = |bytes: &[u8]| {
            assert_eq!(bytes.len(), 77);
            // Readers are not locked out while a caller verifies the bytes.
            assert!(t.src.chunk(0, Access::Block).is_some());
            Err(io::ErrorKind::InvalidData.into())
        };
        assert_eq!(t.src.load_all_checked(&cancel, checked).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!t.src.in_memory());
        let result = t.src.load_all_checked(&cancel, |_| {
            cancel.store(true, Ordering::Relaxed);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert!(!t.src.in_memory());
        assert_eq!(t.src.chunk(0, Access::Cached).unwrap().len(), 77);
        let too_big = Source::from_file(&t.path, open_shared(&t.path).unwrap(), u64::MAX, Arc::new(|| {}));
        assert_eq!(too_big.load_all(&cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
        cancel.store(false, Ordering::Relaxed);
        assert_eq!(too_big.load_all(&cancel).unwrap_err().kind(), io::ErrorKind::OutOfMemory);
        t.src.load_all(&cancel).unwrap();
        assert!(t.src.in_memory());
    }

    #[test]
    fn a_full_load_refuses_a_change_during_the_read_or_after_indexing() {
        use std::fs::FileTimes;
        let no = AtomicBool::new(false);
        for indexed in [true, false] {
            let t = Temp::new("changing-full-load", BATCH + 13);
            let file = std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
            let after = file.metadata().unwrap().modified().unwrap() + Duration::from_secs(10);
            let change = move || {
                use std::io::Write;
                (&file).write_all(b"\n").unwrap();
                file.set_times(FileTimes::new().set_modified(after)).unwrap();
            };
            if indexed {
                assert!(t.build(&no));
                change();
            } else {
                let p = t.src.pager.as_ref().unwrap();
                assert!(p.before_read.set(Box::new(move |offset| {
                    if offset == BATCH as u64 {
                        change();
                    }
                    Ok(())
                })).is_ok());
            }
            assert_eq!(t.src.load_all(&no).unwrap_err().kind(), io::ErrorKind::InvalidData);
            assert!(!t.src.in_memory());
            assert_eq!(t.src.index().is_some(), indexed);
            assert!(t.src.disk().is_some());
        }
    }

    #[test]
    fn indexing_cannot_contradict_a_displayed_page_even_if_the_stamp_matches() {
        use std::io::{Seek, SeekFrom, Write};
        for offset in [0, PAGE + 23] {
            let t = Temp::new("changing-index", PAGE + 37);
            let file = std::fs::OpenOptions::new().write(true).open(&t.path).unwrap();
            let time = file.metadata().unwrap().modified().unwrap();
            let original = t.src.chunk(offset as u64, Access::Block).unwrap()[0];
            (&file).seek(SeekFrom::Start(offset as u64)).unwrap();
            (&file).write_all(b"\n").unwrap();
            file.set_times(std::fs::FileTimes::new().set_modified(time)).unwrap();
            drop(file);
            assert_ne!(original, b'\n');
            assert!(!t.build(&AtomicBool::new(false)));
            assert!(t.src.index().is_none() && t.src.line_unit.get().is_none());
            assert_eq!(t.src.chunk(offset as u64, Access::Cached).unwrap()[0], original);
            assert!(t.src.reinterpret(Enc::Big5, &AtomicBool::new(false)).is_err());
        }
    }

    #[test]
    fn a_full_load_cannot_replace_already_cached_bytes() {
        let t = Temp::new("changed-page", PAGE + 47);
        let at = PAGE as u64 + 46;
        let old = t.src.chunk(at, Access::Block).unwrap()[0];
        let mut changed = std::fs::read(&t.path).unwrap();
        changed[at as usize] ^= 1;
        std::fs::write(&t.path, &changed).unwrap();
        let no = AtomicBool::new(false);
        assert_eq!(t.src.load_all(&no).unwrap_err().kind(), io::ErrorKind::InvalidData);
        assert!(!t.src.in_memory());
        assert_eq!(t.src.chunk(at, Access::Cached).unwrap()[0], old);
        changed[at as usize] = old;
        std::fs::write(&t.path, &changed).unwrap();
        t.src.load_all(&no).unwrap();
        assert!(t.src.in_memory());
        assert_eq!(t.src.cached_bytes(), 0);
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
    fn rejected_page_submission_is_visible_immediately_and_retried_after_the_deadline() {
        static ATTEMPTS: AtomicUsize = AtomicUsize::new(0);
        let t = Temp::new("rejected-submit", 7);
        let p = t.src.pager.as_ref().unwrap();
        let pool = Pool::with_spawner(1, 1, Duration::ZERO, |_| {
            ATTEMPTS.fetch_add(1, Ordering::Relaxed);
            Err(io::ErrorKind::WouldBlock.into())
        });
        assert!(p.test_pool.set(pool).is_ok());
        let lookup = || cached_read(|| t.src.chunk(0, Access::Cached));
        let (result, failed) = lookup();
        assert!(result.is_none() && failed);
        assert!(t.pending().pending.is_empty());
        assert_eq!(ATTEMPTS.load(Ordering::Relaxed), 1);
        *t.pending().failed.get_mut(&0).unwrap() -= RETRY;
        assert!(lookup().1);
        assert!(t.pending().pending.is_empty());
        assert_eq!(ATTEMPTS.load(Ordering::Relaxed), 2);
    }

    // Each disk read gets its own gate. Completion of a reader is observed
    // after it has released the cache lock, regardless of scheduling.
    struct PausedPage {
        file: Temp,
        reading: std::sync::mpsc::Receiver<std::sync::mpsc::Sender<io::Result<()>>>,
        notified: std::sync::mpsc::Receiver<()>,
    }

    impl PausedPage {
        fn new() -> Self {
            use std::sync::mpsc;
            let (notify, notified) = mpsc::channel();
            let (begin, reading) = mpsc::channel();
            let path = support::TempFile::new("drop-pages", &vec![b'a'; PAGE]);
            let src = Source::from_pinned(&path, open_shared(&path).unwrap(), PAGE as u64, Arc::new(move || {
                let _ = notify.send(());
            }));
            let file = Temp { src, path, lines: 0 };
            assert!(file.build(&AtomicBool::new(false)));
            let pager = file.src.pager.as_ref().unwrap();
            assert!(pager.test_pool.set(Pool::new(2, 2, Duration::ZERO)).is_ok());
            assert!(pager.before_read.set(Box::new(move |at| {
                assert_eq!(at, 0);
                let (release, wait) = mpsc::channel();
                begin.send(release).unwrap();
                wait.recv_timeout(Duration::from_secs(5)).map_err(|_| io::ErrorKind::TimedOut)?
            })).is_ok());
            Self { file, reading, notified }
        }

        fn started(&self) -> std::sync::mpsc::Sender<io::Result<()>> {
            self.reading.recv_timeout(Duration::from_secs(5)).unwrap()
        }

        fn completed(&self) {
            self.notified.recv_timeout(Duration::from_secs(5)).unwrap();
        }
    }

    #[test]
    fn the_first_published_page_wins_over_a_late_read_or_failure() {
        for screen_first in [false, true] {
            for late_fails in [false, true] {
                let t = PausedPage::new();
                let src = &t.file.src;
                std::thread::scope(|scope| {
                    assert!(src.chunk(0, Access::Cached).is_none());
                    let screen = t.started();
                    let worker = scope.spawn(|| src.chunk(0, Access::Block));
                    let blocking = t.started();
                    let mut worker = Some(worker);
                    let (first, late) = if screen_first { (screen, blocking) } else { (blocking, screen) };
                    first.send(Ok(())).unwrap();
                    if screen_first {
                        t.completed();
                    } else {
                        assert_eq!(worker.take().unwrap().join().unwrap().unwrap()[0], b'a');
                    }
                    let shown = src.chunk(0, Access::Cached).unwrap();
                    assert_eq!(shown[0], b'a');
                    std::fs::write(&t.file.path, vec![b'b'; PAGE]).unwrap();
                    late.send(if late_fails { Err(io::ErrorKind::Interrupted.into()) } else { Ok(()) }).unwrap();
                    if let Some(worker) = worker {
                        let page = worker.join().unwrap().unwrap();
                        assert!(Arc::ptr_eq(&page.data, &shown.data));
                    } else {
                        t.completed();
                    }
                    let current = src.chunk(0, Access::Cached).unwrap();
                    assert!(Arc::ptr_eq(&current.data, &shown.data));
                    assert_eq!(current[PAGE - 1], b'a');
                    assert!(t.file.pending().failed.is_empty());
                    assert!(t.file.pending().pending.is_empty());
                });
            }
        }
    }

    #[test]
    fn a_blocking_failure_leaves_the_screen_request_in_charge() {
        let t = PausedPage::new();
        let src = &t.file.src;
        assert!(src.chunk(0, Access::Cached).is_none());
        let screen = t.started();
        std::thread::scope(|scope| {
            let other = scope.spawn(|| src.chunk(0, Access::Block));
            t.started().send(Err(io::ErrorKind::Interrupted.into())).unwrap();
            assert!(other.join().unwrap().is_none());
        });
        let pending = t.file.pending().pending.contains(&0);
        let (bytes, failed) = cached_read(|| src.chunk(0, Access::Cached));
        screen.send(Ok(())).unwrap();
        t.completed();
        assert!(pending && bytes.is_none() && !failed);
        assert!(t.reading.try_recv().is_err());
        assert_eq!(src.chunk(0, Access::Cached).unwrap()[0], b'a');
    }

    #[test]
    fn a_retired_failure_does_not_delay_the_next_screen_request() {
        let t = PausedPage::new();
        let src = &t.file.src;
        assert!(src.chunk(0, Access::Cached).is_none());
        t.started().send(Err(io::ErrorKind::UnexpectedEof.into())).unwrap();
        t.completed();
        assert!(t.file.pending().failed.contains_key(&0));
        src.drop_pages();
        let (bytes, failed) = cached_read(|| src.chunk(0, Access::Cached));
        assert!(bytes.is_none() && !failed);
        t.started().send(Ok(())).unwrap();
        t.completed();
        assert_eq!(src.chunk(0, Access::Cached).unwrap()[0], b'a');
    }

    #[test]
    fn cached_snapshot_reads_finish_while_the_disk_is_held() {
        let t = PausedPage::new();
        let snap = crate::Snapshot::from_source(t.file.src.clone(), Enc::Utf8);
        let start = Instant::now();
        assert!(snap.read(10, 20, Access::Cached).is_none());
        let release = t.started();
        let (data, failed) = cached_read(|| snap.read(10, 20, Access::Cached));
        assert!(data.is_none() && !failed);
        assert_eq!(t.file.src.cached_bytes(), 0);
        assert_eq!(t.file.pending().pending.len(), 1);
        release.send(Ok(())).unwrap();
        t.completed();
        assert_eq!(snap.read(10, 20, Access::Cached).unwrap(), b"aaaaaaaaaa");
        assert!(start.elapsed() < Duration::from_secs(5));
    }

    #[test]
    fn drop_pages_discards_an_edit_read_that_finishes_late() {
        use crate::{Document, EditKind, Snapshot};
        let t = PausedPage::new();
        let src = &t.file.src;
        let mut doc = Document::new(Snapshot::from_source(src.clone(), Enc::Utf8));
        doc.check_edit(7, 11, b"x\ny").unwrap();
        assert!(t.file.pending().pending.is_empty());
        doc.try_edit(7, 11, b"x\ny", 0, EditKind::Single).unwrap();
        let release = t.started();
        src.drop_pages();
        release.send(Ok(())).unwrap();
        t.completed();
        assert_eq!(src.cached_bytes(), 0);
        assert!(t.file.pending().pending.is_empty());
    }

    #[test]
    fn drop_pages_separates_a_new_request_from_an_older_failure() {
        let t = PausedPage::new();
        let src = &t.file.src;
        assert!(src.chunk(0, Access::Cached).is_none());
        let old = t.started();
        src.drop_pages();
        assert!(t.file.pending().pending.is_empty());
        assert!(src.chunk(0, Access::Cached).is_none());
        let current = t.started();
        old.send(Err(io::ErrorKind::PermissionDenied.into())).unwrap();
        t.completed();
        assert!(t.file.pending().pending.contains(&0));
        let (data, failed) = cached_read(|| src.chunk(0, Access::Cached));
        assert!(data.is_none() && !failed);
        current.send(Ok(())).unwrap();
        t.completed();
        assert_eq!(src.chunk(0, Access::Cached).unwrap()[0], b'a');
        assert!(t.file.pending().pending.is_empty());
        assert_eq!(src.cached_bytes(), PAGE);
    }

    #[test]
    fn drop_pages_preserves_a_blocking_read_without_refilling_the_cache() {
        let t = PausedPage::new();
        let src = &t.file.src;
        std::thread::scope(|scope| {
            let read = scope.spawn(|| src.chunk(0, Access::Block).unwrap());
            let release = t.started();
            src.drop_pages();
            release.send(Ok(())).unwrap();
            let bytes = read.join().unwrap();
            assert_eq!((bytes.len(), bytes[0]), (PAGE, b'a'));
        });
        assert_eq!(src.cached_bytes(), 0);
    }

    #[test]
    fn cached_returns_while_the_reader_is_still_blocked() {
        use std::sync::mpsc;
        let t = Temp::new("gated-page", 7);
        let pager = t.src.pager.as_ref().unwrap();
        let (began, reading) = mpsc::channel();
        let (open, wait) = mpsc::channel();
        let gate = Mutex::new(wait);
        assert!(pager.before_read.set(Box::new(move |_| {
            began.send(()).unwrap();
            gate.lock().unwrap().recv_timeout(Duration::from_secs(5)).unwrap();
            Ok(())
        })).is_ok());
        let (returned, cached) = mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(|| returned.send(cached_read(|| t.src.chunk(0, Access::Cached))).unwrap());
            reading.recv_timeout(Duration::from_secs(5)).unwrap();
            let (page, failed) = cached.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(page.is_none() && !failed);
            assert!(t.pending().pending.contains(&0));
            open.send(()).unwrap();
        });
        let start = Instant::now();
        while t.src.chunk(0, Access::Cached).is_none() {
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::yield_now();
        }
    }

    #[test]
    fn reinterpret_waits_for_the_visible_original_page_and_can_be_cancelled() {
        let t = Temp::new("visible-reinterpret", PAGE);
        for stop in [false, true] {
            t.pending().pending.insert(0);
            let cancel = AtomicBool::new(false);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(Duration::from_millis(100));
                    cancel.store(stop, Ordering::Relaxed);
                    t.pending().pending.remove(&0);
                });
                let result = t.src.reinterpret(Enc::Big5, &cancel);
                if stop {
                    assert!(result.is_err_and(|e| e.kind() == io::ErrorKind::Interrupted));
                } else {
                    assert_eq!(result.unwrap().index().unwrap().total, t.lines);
                    assert!(t.pending().pending.is_empty());
                }
            });
            assert!(t.src.index().is_none());
        }
    }

    #[test]
    fn incompatible_line_indexes_are_refused_without_replacing_a_valid_one() {
        let cancel = AtomicBool::new(false);
        for (first, other) in [
            (Enc::Utf8, Enc::Utf16Le),
            (Enc::Utf16Le, Enc::Utf16Be),
            (Enc::Utf16Be, Enc::Big5),
        ] {
            let s = Source::from_bytes(first.encode("a\nb").unwrap(), first);
            assert!(!s.build_index(other, 2, &cancel, &|_| {}));
            assert_eq!(s.newlines_before(s.len(), first, Access::Block), Some(1));
            assert_eq!(s.after_newline(1, first, Access::Block), Some(2 * first.unit() as u64));
            assert_eq!(s.newlines_before(s.len(), other, Access::Block), None);
            assert_eq!(s.after_newline(1, other, Access::Block), None);
            assert!(s.reinterpret(other, &cancel).is_ok());
        }
        let s = Source::from_bytes(vec![0xa4, 0x40, b'\n'], Enc::Utf8);
        assert!(s.build_index(Enc::Big5, 2, &cancel, &|_| {}));
        assert!(s.character_anchor(Enc::Big5, 1).is_some());
        assert_eq!(s.after_newline(1, Enc::Big5, Access::Block), Some(3));
    }

    #[test]
    fn a_second_multibyte_encoding_requires_its_own_map() {
        let no = AtomicBool::new(false);
        let src = Source::from_bytes(vec![0xa4; PAGE], Enc::Big5);
        let first = src.character_anchor(Enc::Big5, 77).unwrap();
        for other in [Enc::Gb18030, Enc::ShiftJis, Enc::EucKr] {
            assert!(!src.build_index(other, 2, &no, &|_| panic!("already incompatible")));
            assert_eq!(src.character_anchor(other, 77), None);
            assert_eq!(src.character_anchor(Enc::Big5, 77), Some(first));
            let copy = src.reinterpret(other, &no).unwrap();
            assert!(copy.character_anchor(other, 77).is_some());
        }
        assert!(src.build_index(Enc::Big5, 1, &no, &|_| {}));
        assert!(src.build_index(Enc::Utf8, 1, &no, &|_| {}));
    }

    #[test]
    fn concurrent_multibyte_indexes_report_only_the_published_encoding() {
        let src = Source::from_bytes(vec![0xa4; PAGE], Enc::Utf8);
        let barrier = std::sync::Barrier::new(2);
        let index = |enc| src.build_index(enc, 1, &AtomicBool::new(false), &|_| { barrier.wait(); });
        std::thread::scope(|scope| {
            let other = scope.spawn(|| index(Enc::Gb18030));
            let big5 = index(Enc::Big5);
            let gb = other.join().unwrap();
            assert_ne!(big5, gb);
            assert_eq!(src.character_anchor(Enc::Big5, 9).is_some(), big5);
            assert_eq!(src.character_anchor(Enc::Gb18030, 9).is_some(), gb);
        });
    }

    #[test]
    fn line_offsets_past_four_gibibytes_use_the_full_page_number() {
        // Only the final page is needed. No giant file or allocation.
        let start = 1u64 << 32;
        let page = start / PAGE as u64;
        let t = Temp::new("wide-offset", 0);
        let src = Source::from_pinned(&t.path, open_shared(&t.path).unwrap(), start + 2, Arc::new(|| {}));
        let counts = (0..=page).map(|i| u64::from(i == page));
        assert!(src.index.set(LineIndex::from_counts(counts)).is_ok());
        let pager = src.pager.as_ref().unwrap();
        pager.cache.lock().unwrap().map.insert(page, (Arc::new(b"x\n".to_vec()), 0));
        assert_eq!(src.after_newline(1, Enc::Utf8, Access::Cached), Some(start + 2));
        assert_eq!(src.newlines_before(start + 1, Enc::Utf8, Access::Cached), Some(0));
    }

    #[test]
    fn an_impossible_length_never_publishes_a_partial_index() {
        assert!(index_slots::<PageLines>(usize::MAX).is_none());
        let t = Temp::new("impossible-index", 8);
        for enc in [Enc::Utf8, Enc::Big5] {
            let src = Source::from_pinned(&t.path, open_shared(&t.path).unwrap(), u64::MAX, Arc::new(|| {}));
            assert!(!src.build_index(enc, 2, &AtomicBool::new(false), &|_| panic!("unexpected progress")));
            assert!(src.index().is_none() && src.characters.get().is_none() && src.line_unit.get().is_none());
            assert_eq!(src.read_failures(), 0);
        }
    }

    #[test]
    fn concurrent_indexes_cannot_both_publish_incompatible_line_units() {
        let t = Temp::new("index-race", PAGE);
        let barrier = std::sync::Barrier::new(2);
        let cancel = AtomicBool::new(false);
        let index = |enc| t.src.build_index(enc, 1, &cancel, &|_| { barrier.wait(); });
        std::thread::scope(|scope| {
            let other = scope.spawn(|| index(Enc::Utf16Le));
            let first = index(Enc::Utf8);
            assert_ne!(first, other.join().unwrap());
            assert_eq!(t.total(), if first { t.lines } else { 0 });
        });
    }

    #[test]
    fn short_or_cancelled_multibyte_indexes_never_publish_a_partial_map() {
        let t = Temp::new("partial-map", BATCH + 2);
        let cancel = AtomicBool::new(false);
        assert!(!t.src.build_index(Enc::Big5, 1, &cancel, &|_| cancel.store(true, Ordering::Relaxed)));
        assert!(t.src.index().is_none() && t.src.character_anchor(Enc::Big5, 0).is_none());
        cancel.store(false, Ordering::Relaxed);
        std::fs::OpenOptions::new().write(true).open(&t.path).unwrap().set_len(BATCH as u64).unwrap();
        assert!(!t.src.build_index(Enc::Big5, 2, &cancel, &|_| {}));
        assert!(t.src.index().is_none() && t.src.character_anchor(Enc::Big5, 0).is_none());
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
    fn loading_yields_once_while_a_page_is_stuck_and_obeys_cancel() {
        let t = Temp::new("load-priority", 4 * BATCH);
        t.pending().pending.insert(0);
        let cancel = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                std::thread::sleep(Duration::from_millis(50));
                cancel.store(true, Ordering::Relaxed);
            });
            assert_eq!(t.src.load_all(&cancel).unwrap_err().kind(), io::ErrorKind::Interrupted);
        });
        assert!(!t.src.in_memory());
        cancel.store(false, Ordering::Relaxed);
        let start = Instant::now();
        t.src.load_all(&cancel).unwrap();
        assert!(start.elapsed() >= YIELD_LIMIT && start.elapsed() < 3 * YIELD_LIMIT);
        assert!(t.src.in_memory());
    }

    #[test]
    fn reinterpretation_during_publication_always_has_a_source() {
        let t = Temp::new("resident-transition", 64);
        let bytes = std::fs::read(&t.path).unwrap();
        let go = AtomicBool::new(false);
        for _ in 0..16 {
            let src = Source::from_pinned(&t.path, open_shared(&t.path).unwrap(), 64, Arc::new(|| {}));
            let ready = std::sync::Barrier::new(2);
            std::thread::scope(|s| {
                s.spawn(|| src.load_all_checked(&go, |_| {
                    ready.wait();
                    Ok(())
                }).unwrap());
                ready.wait();
                for _ in 0..2 {
                    let other = src.reinterpret(Enc::Utf16Le, &go).unwrap();
                    let mut out = [0; 64];
                    other.read_at(0, &mut out).unwrap();
                    assert_eq!(out.as_slice(), bytes);
                    assert_eq!(other.index().unwrap().total, 0);
                }
            });
            assert!(src.in_memory());
        }
    }

    #[test]
    fn a_continuously_pending_page_has_one_wait_budget() {
        let t = Temp::new("shared-wait", 2 * PAGE);
        let go = AtomicBool::new(false);
        let expired = Instant::now() - YIELD_LIMIT;
        let mut waiting = Some(expired);
        t.pending().pending.insert(0);
        t.src.yield_to_screen(&go, &mut waiting);
        assert_eq!(waiting, Some(expired));
        t.pending().pending.remove(&0);
        t.src.yield_to_screen(&go, &mut waiting);
        assert_eq!(waiting, None);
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

    #[test]
    fn ending_kinds_and_indexed_offsets_in_each_encoding() {
        for enc in Enc::ALL {
            for (text, mixed, cr_only, first_crlf, offsets) in [
                ("", false, false, None, &[][..]),
                ("abc", false, false, None, &[][..]),
                ("\r", false, true, Some(false), &[1][..]),
                ("a\rb\r", false, true, Some(false), &[2, 4][..]),
                ("\n\n", false, false, Some(false), &[1, 2][..]),
                ("\r\nx\r\n", false, false, Some(true), &[2, 5][..]),
                ("\r\nx\n", true, false, Some(true), &[2, 4][..]),
                ("\r\nx\r", true, false, Some(true), &[2][..]),
                ("\ra\n", true, false, Some(false), &[3][..]),
                ("\n\r\n", true, false, Some(false), &[1, 3][..]),
                ("\r\r\n", true, false, Some(false), &[3][..]),
                ("\n\n\r\n", true, false, Some(false), &[1, 2, 4][..]),
                ("\r\n\r\r", true, false, Some(true), &[2][..]),
                ("a\r\nb\rc\nd", true, false, Some(true), &[3, 7][..]),
            ] {
                let src = Source::from_bytes(enc.encode(text).unwrap(), enc);
                let ix = src.index().unwrap();
                assert_eq!((ix.mixed, ix.cr_only, ix.first_crlf), (mixed, cr_only, first_crlf), "{enc:?} {text:?}");
                assert_eq!(ix.total, offsets.len() as u64);
                assert_eq!(src.after_newline(0, enc, Access::Block), None);
                assert_eq!(src.after_newline(ix.total + 1, enc, Access::Block), None);
                for (n, &pos) in offsets.iter().enumerate() {
                    let end = (pos * enc.unit()) as u64;
                    assert_eq!(src.after_newline(n as u64 + 1, enc, Access::Block), Some(end));
                    assert_eq!(src.newlines_before(end - 1, enc, Access::Block), Some(n as u64));
                    assert_eq!(src.newlines_before(end, enc, Access::Block), Some(n as u64 + 1));
                }
            }
        }
    }

    #[test]
    fn break_helpers_keep_lf_semantics_and_only_match_aligned_complete_units() {
        for enc in Enc::ALL {
            let u = enc.unit();
            let mut data = enc.encode("a\rb\nc\r").unwrap();
            if u == 2 {
                data.extend(enc.encode("\u{0d0a}\u{0a0d}").unwrap());
                data.push(b'\n');
            }
            assert_eq!(enc.count_newlines(&data), 1);
            assert_eq!(enc.after_nth_newline(&data, 1), Some(4 * u));
            assert_eq!(enc.after_last_newline(&data), Some(4 * u));
            assert_eq!(enc.count_breaks(&data, true), 2);
            assert_eq!(enc.after_nth_break(&data, 0, true), None);
            assert_eq!(enc.after_nth_break(&data, 1, true), Some(2 * u));
            assert_eq!(enc.after_nth_break(&data, 2, true), Some(6 * u));
            assert_eq!(enc.after_nth_break(&data, 3, true), None);
            assert_eq!(enc.after_last_break(&data, true), Some(6 * u));
            let src = Source::from_bytes(data, enc);
            assert_eq!(src.index().unwrap().total, 1);
            assert!(src.index().unwrap().mixed);
        }
    }

    #[test]
    fn crlf_across_sample_page_and_parallel_job_edges() {
        for enc in Enc::ALL {
            let u = enc.unit();
            let cuts = [64 * 1024, PAGE, BATCH, 4 << 20];
            let mut bytes = vec![0; (4 << 20) + u];
            for split in cuts {
                bytes[split - u..split + u].copy_from_slice(&enc.encode("\r\n").unwrap());
            }
            let t = Temp::new("line-kinds", 0);
            std::fs::write(&t.path, &bytes).unwrap();
            let src = Source::from_file(&t.path, open_shared(&t.path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
            assert!(src.build_index(enc, 3, &AtomicBool::new(false), &|_| {}));
            assert_eq!(src.cached_bytes(), 0);
            let ix = src.index().unwrap();
            assert_eq!((ix.total, ix.mixed, ix.cr_only, ix.first_crlf), (4, false, false, Some(true)));
            for (i, split) in cuts.into_iter().enumerate() {
                assert_eq!(src.newlines_before(split as u64, enc, Access::Block), Some(i as u64));
                assert_eq!(src.after_newline(i as u64 + 1, enc, Access::Block), Some((split + u) as u64));
            }
        }
    }

    #[test]
    fn cr_only_pages_use_cr_offsets_unless_another_page_contains_lf() {
        for enc in Enc::ALL {
            let u = enc.unit();
            let mut bytes = vec![0; 2 * PAGE];
            for end in [PAGE, PAGE + u, 2 * PAGE] {
                bytes[end - u..end].copy_from_slice(&enc.encode("\r").unwrap());
            }
            let src = Source::from_bytes(bytes.clone(), enc);
            let ix = src.index().unwrap();
            assert_eq!((ix.total, ix.cr_only, ix.mixed, ix.first_crlf), (3, true, false, Some(false)));
            assert_eq!(src.newlines_before(PAGE as u64, enc, Access::Cached), Some(1));
            assert_eq!(src.after_newline(2, enc, Access::Cached), Some((PAGE + u) as u64));

            bytes.extend(enc.encode("\n").unwrap());
            let src = Source::from_bytes(bytes, enc);
            let ix = src.index().unwrap();
            assert_eq!((ix.total, ix.cr_only, ix.mixed, ix.first_crlf), (1, false, true, Some(false)));
            assert_eq!(src.newlines_before((2 * PAGE) as u64, enc, Access::Cached), Some(0));
            assert_eq!(src.after_newline(1, enc, Access::Cached), Some(src.len()));
        }
    }

    #[test]
    fn utf8_checks_do_not_skip_cr_only_jobs() {
        for job in [BATCH, 4 << 20] {
            let mut bytes = vec![b'x'; job];
            bytes.extend_from_slice(b"x\rx\xff\r");
            let src = Source::from_bytes(bytes, Enc::Utf8);
            assert_eq!(src.not_utf8(), Some((job + 3) as u64));
            assert!(src.index().unwrap().cr_only);
        }
    }

    fn first_bad(bytes: &[u8], sizes: impl Fn() -> usize) -> Option<u64> {
        let mut rest = bytes;
        first_not_utf8(std::iter::from_fn(|| {
            (!rest.is_empty()).then(|| {
                let (block, after) = rest.split_at(sizes().clamp(1, rest.len()));
                rest = after;
                Utf8Edges::scan(block)
            })
        }))
    }

    #[test]
    fn utf8_checks_agree_with_the_whole_file_however_it_is_cut() {
        let parts: [&[u8]; 14] = [
            b"a", b"\n", "é".as_bytes(), "中".as_bytes(), "😀".as_bytes(), b"\x80", b"\xa4", b"\xc2",
            b"\xe0\x80", b"\xed\xa0", b"\xf0\x90", b"\xf4\x90", b"\xff", b"\xc0",
        ];
        let state = std::cell::Cell::new(0x2545_F491_4F6C_DD1Du64);
        let next = |n: usize| {
            let mut x = state.get();
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            state.set(x);
            (x % n as u64) as usize
        };
        for round in 0..100_000 {
            // Mostly valid text, so that late errors and clean files occur too.
            let kinds = if round % 3 == 0 { parts.len() } else { 5 };
            let mut bytes = Vec::new();
            for _ in 0..next(12) {
                bytes.extend_from_slice(parts[if next(9) == 0 { next(parts.len()) } else { next(kinds) }]);
            }
            let want = std::str::from_utf8(&bytes).err().map(|e| e.valid_up_to() as u64);
            let widest = 1 + next(8);
            assert_eq!(first_bad(&bytes, || 1 + next(widest)), want, "{bytes:02x?}");
        }
    }

    #[test]
    fn utf8_checks_cover_lines_cut_by_job_boundaries() {
        let found = |bytes: Vec<u8>| Source::from_bytes(bytes, Enc::Utf8).not_utf8();
        // No newline anywhere.
        let mut bytes = vec![b'a'; 3 * BATCH];
        for at in [BATCH + 5, BATCH - 1, BATCH, 2 * BATCH - 1] {
            let mut bad = bytes.clone();
            bad[at..at + 2].copy_from_slice(b"\xa4\xa4");
            assert_eq!(found(bad), Some(at as u64));
        }
        // Only the line across the boundary is damaged.
        let mut lines = bytes.clone();
        lines.iter_mut().skip(3999).step_by(4000).for_each(|b| *b = b'\n');
        lines[BATCH - 566..BATCH - 564].copy_from_slice(b"\xa4\xa4");
        assert_eq!(found(lines), Some((BATCH - 566) as u64));
        // A character across the boundary is not an error; one cut short by the end is.
        for split in 1..4 {
            bytes[BATCH - split..BATCH - split + 4].copy_from_slice("😀".as_bytes());
            assert_eq!(found(bytes.clone()), None);
            assert_eq!(found(bytes[..BATCH - split + 3].to_vec()), Some((BATCH - split) as u64));
            bytes[BATCH - split..BATCH - split + 4].copy_from_slice(b"aaaa");
        }
        let t = Temp::new("utf8-cancel", 2 * BATCH);
        std::fs::write(&t.path, vec![0xff; 2 * BATCH]).unwrap();
        assert!(!t.build(&AtomicBool::new(true)));
        assert_eq!(t.src.not_utf8(), None);
    }

    #[test]
    fn reinterpretation_preserves_memory_and_pinned_handles_and_never_reuses_an_index() {
        let data = Enc::Utf16Be.encode("\u{feff}字\r\nx\r\n").unwrap();
        let mem = Source::from_bytes(data.clone(), Enc::Utf8);
        let t = Temp::new("interpret", data.len());
        std::fs::write(&t.path, &data).unwrap();
        let disk = Source::from_pinned(&t.path, open_shared(&t.path).unwrap(), data.len() as u64, Arc::new(|| {}));
        let no = AtomicBool::new(false);
        assert!(disk.build_index(Enc::Utf8, 1, &no, &|_| {}));
        for input in [mem, disk] {
            let indexed = input.reinterpret(Enc::Utf16Be, &no).unwrap();
            assert_ne!(indexed.id(), input.id());
            assert_eq!(indexed.index().unwrap().first_crlf, Some(true));
            assert_eq!(input.index().unwrap().first_crlf, Some(false));
            assert_eq!(input.in_memory(), indexed.in_memory());
            if let Some(bytes) = input.mem.get() {
                assert!(Arc::ptr_eq(bytes, indexed.mem.get().unwrap()));
            } else {
                assert!(indexed.pager.as_ref().unwrap().was.is_none());
            }
            let mut buf = vec![0; data.len()];
            indexed.read_at(0, &mut buf).unwrap();
            assert_eq!(buf, data);
            assert!(input.reinterpret(Enc::Utf16Le, &AtomicBool::new(true)).is_err());
        }
    }

    #[test]
    fn undo_charges_reserved_capacity_and_caps_paged_buffers() {
        let mut bytes = Vec::with_capacity(2 * PAGE);
        bytes.push(b'x');
        let capacity = bytes.capacity() as u64;
        let mem = Source::from_bytes(bytes, Enc::Utf8);
        assert!(mem.retained_bound() >= capacity + size_of::<u64>() as u64);

        let t = Temp::new("undo-size", 32);
        assert!(t.src.retained_bound() < PAGE as u64);
        // Only the declared length matters here. No need to read or create a large file.
        let len = 1u64 << 34;
        let paged = Source::from_file(&t.path, open_shared(&t.path).unwrap(), len, Arc::new(|| {}));
        let max_buffers = (CACHE_PAGES * PAGE) as u64;
        let prefixes = len.div_ceil(PAGE as u64) * size_of::<u64>() as u64;
        assert!(paged.retained_bound() >= max_buffers + prefixes);
        assert!(paged.retained_bound() < max_buffers + prefixes + PAGE as u64);
        assert_eq!(paged.cached_bytes(), 0);
    }

    #[test]
    fn paged_character_anchors_span_jobs_without_loading_cache_or_changing_the_line_index() {
        let job = 4 << 20;
        let no = AtomicBool::new(false);
        for (enc, code) in [
            (Enc::Big5, &[0xa4, 0xa4][..]),
            (Enc::ShiftJis, &[0x81, 0x81]),
            (Enc::EucKr, &[0x81, 0x81]),
            (Enc::Gb18030, &[0x81, b'0', 0x81, b'0']),
        ] {
            let mut bytes = vec![b'x'];
            bytes.extend(code.repeat((job + PAGE) / code.len()));
            let t = Temp::new("mbcs-index", 0);
            std::fs::write(&t.path, &bytes).unwrap();
            let src = Source::from_pinned(&t.path, open_shared(&t.path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
            assert!(src.build_index(Enc::Utf8, 2, &no, &|_| {}));
            let original = src.index().unwrap();
            assert_eq!(src.character_anchor(enc, job as u64), None);
            assert!(!src.build_index(enc, 2, &AtomicBool::new(true), &|_| {}));
            assert_eq!(src.character_anchor(enc, job as u64), None);
            assert!(src.build_index(enc, 3, &no, &|_| {}));
            assert!(std::ptr::eq(original, src.index().unwrap()));
            for cut in [PAGE, BATCH, job, job + PAGE] {
                let anchor = src.character_anchor(enc, cut as u64).unwrap();
                assert_eq!(anchor as usize, cut + 1 - code.len());
                assert_eq!(enc.step_to(&bytes, anchor as usize, cut), cut + 1);
            }
            assert_eq!(src.cached_bytes(), 0);
            assert_eq!(src.read_failures(), 0);
        }
    }
}
