//! A separate window gets one saved, local file. Only the child we started
//! can confirm its load on this process's private stdout pipe.
use crate::app::{deliver, App};
use crate::background;
use crate::files::Stamp;
use crate::instance::{local, same_saved};
use crate::tab::{Act, State, Tab, Version};
use fastedit_core::session::{Entry, Session};
use fastedit_core::{Snapshot, SMALL_FILE};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::core::BOOL;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
use windows::Win32::System::Pipes::PeekNamedPipe;

pub(crate) const FROM_TAB: &str = "--from-tab";
pub(crate) const BENCH: &str = "量測版不支援在新視窗開啟檔案，請使用一般版。";
const SAVE_FIRST: &str = "請先將檔案儲存到本機一般資料夾，再於新視窗開啟。";
const UNCERTAIN: &str = "無法核對新視窗中的檔案與原頁籤相同，已保留原頁籤。新視窗可能已開啟。";
const TIMED_OUT: &str = "新視窗未能在 30 秒內完成核對，已保留原頁籤。請先確認新視窗是否已開啟。";
const FAILED: &str = "無法在新視窗開啟，已保留原頁籤。";
// How long a child of ours may take to close when asked.
const CLOSING: Duration = Duration::from_secs(2);
const WAIT: Duration = Duration::from_secs(30);
const READY: [u8; 3] = *b"FE1";
const RETAINED: [u8; 3] = *b"FE2";

/// Both answers leave the child open. Only Ready permits closing the
/// original after the parent has rechecked its own tab and the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Answer {
    Ready,
    Retained,
}

// One maximum-length Windows path encoded as UTF-8 plus the entry's fixed fields.
const MAX_INPUT: usize = 128 << 10;

// Holding a shortcut down must not leave a trail of blocked workers and child windows.
static STARTING: AtomicBool = AtomicBool::new(false);

struct Starting;

impl Drop for Starting {
    fn drop(&mut self) {
        STARTING.store(false, Ordering::Release);
    }
}

impl Starting {
    fn deliver(self, id: u64, origin: Origin, moving: bool, until: Instant, mut child: Result<Child, bool>) {
        deliver(id, Version::Any, move |a, i| {
            // Even an expired result owns the launch until the UI handles
            // it, or the queue discards the callback for a vanished tab.
            let _guard = self;
            if Instant::now() >= until {
                a.tabs[i].buf.message = TIMED_OUT.into();
                return;
            }
            match &mut child {
                Ok(child) => {
                    let confirmed = Instant::now() < until && matches!(child.try_wait(), Ok(None));
                    a.finish_window(i, origin, moving, confirmed);
                }
                Err(true) => a.finish_window(i, origin, moving, false),
                Err(false) => a.tabs[i].buf.message = FAILED.into(),
            }
        });
    }
}

pub(crate) struct Request {
    entry: Entry,
    read_only: bool,
    start: u64,
    tab: u64,
}

fn local_name(e: &Entry) -> Option<&Path> {
    use std::path::{Component, Prefix};
    let name = e.path.as_deref()?;
    let path = Path::new(name);
    let disk = matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)));
    (e.local_only && disk && path.is_absolute() && fast_protocol::is_path_accepted(name)).then_some(path)
}

/// This switch is public input. Never accept a backup reference, a recent
/// list, a second file or an instruction to follow an unverified path.
fn decode(bytes: &[u8]) -> Option<Request> {
    if bytes.len() > MAX_INPUT {
        return None;
    }
    // Two view properties not stored in a session: the user's read-only
    // choice and how many initial bytes the original view treats as a BOM.
    let [read_only @ 0..=1, start @ (0 | 2 | 3), session @ ..] = bytes else { return None };
    let (generation, mut record) = Session::decode_generation(session).ok()?;
    if generation != 0 || record.tabs.len() != 1 || !record.recent.is_empty() {
        return None;
    }
    let entry = record.tabs.pop()?;
    if entry.backup.is_some() || entry.previous_backup.is_some() || entry.encrypt_next
        || entry.enc.is_none() || entry.confirm_original || entry.stamp?.identity.is_none()
    {
        return None;
    }
    local_name(&entry)?;
    Some(Request { entry, tab: 0, read_only: *read_only != 0, start: u64::from(*start) })
}

fn pinned(entry: &Entry) -> io::Result<local::Pinned> {
    let path = local_name(entry).ok_or(io::ErrorKind::InvalidInput)?;
    let pin = local::pin(path)?;
    crate::files::outside_private(pin.file())?;
    if Some(Stamp::of(pin.file())?.into()) != entry.stamp {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(pin)
}

fn pipe(stream: &impl AsRawHandle) -> bool {
    // SAFETY: The borrowed stream owns its handle throughout the query.
    unsafe { GetFileType(HANDLE(stream.as_raw_handle())) == FILE_TYPE_PIPE }
}

pub(crate) fn receive() -> Option<Request> {
    receive_from(io::stdin(), &io::stdout())
}

fn receive_from(input: impl Read + AsRawHandle + Send + 'static, output: &impl AsRawHandle) -> Option<Request> {
    if !pipe(&input) || !pipe(output) {
        return None;
    }
    let (tx, rx) = mpsc::sync_channel(1);
    background::spawn(move || {
        let mut bytes = vec![];
        if input.take(MAX_INPUT as u64 + 1).read_to_end(&mut bytes).is_ok() {
            // Validate before showing any tab. The local-only reader checks
            // the actual handle again before it reads the file.
            let _ = tx.send(decode(&bytes).filter(|r| pinned(&r.entry).is_ok()));
        }
    })
    .ok()?;
    // On timeout launch exits this child, including any blocked input reader.
    rx.recv_timeout(Duration::from_secs(5)).ok()?
}

impl App {
    pub(crate) fn accept_window(&mut self, mut request: Request) {
        if self.tabs.len() != 1 || !self.tab().buf.is_blank() || self.tab().view.comp.is_some() || !self.tab().view.queue.is_empty() {
            return reply(Answer::Retained);
        }
        // Reuse session restoration's byte-boundary checks, encoding and
        // local-only reader without opening the primary window's session.
        let mut tab = Tab::dormant(&request.entry);
        request.tab = tab.id;
        tab.buf.read_only = request.read_only;
        self.recent.remove(self.id());
        self.recent.used(tab.id);
        *self.tab_mut() = tab;
        self.window_request = Some(request);
        self.shown();
    }

    /// Only called on a successful scan. An unrelated tab, another reload,
    /// or typing into the new window cannot acknowledge the original request.
    pub(crate) fn window_loaded(&mut self, i: usize) {
        let t = &self.tabs[i];
        // Line counts arrive after the scan; this is called again then.
        if self.window_request.as_ref().is_none_or(|r| r.tab != t.id) || t.buf.doc.snapshot().newlines().is_none() {
            return;
        }
        let Some(request) = self.window_request.take() else { return };
        let e = &request.entry;
        let b = &t.buf;
        if b.opening != 1
            || b.token != 1
            || !b.local_only
            || !settled(t)
            || b.read_only != request.read_only
            || t.mark != e.mark
            || b.start != request.start
            || b.stamp.map(Into::into) != e.stamp
            || b.path.as_deref() != local_name(e)
            || Some(b.doc.snapshot().enc) != e.enc
            || e.digest.is_some_and(|d| b.digest != Some(d))
            || (t.view.top, t.view.caret, t.view.anchor, t.view.x) != (e.top, e.caret, e.anchor, e.x)
        {
            return reply(Answer::Retained);
        }
        self.tabs[i].buf.crlf = e.crlf;
        // No file name, metadata, fingerprint, or text is ever returned.
        reply(Answer::Ready);
    }
}

/// Only the matching child tab can end its parent's wait. A failed load
/// must not be acknowledged later by a retry, even if that retry works.
pub(crate) fn unavailable(pending: &mut Option<Request>, tab: u64) {
    if pending.take_if(|r| r.tab == tab).is_some() {
        reply(Answer::Retained);
    }
}

#[cfg(not(test))]
fn reply(answer: Answer) {
    let _ = background::spawn(move || send_reply(io::stdout(), answer));
}

#[cfg(test)]
fn reply(answer: Answer) {
    tests::REPLY.set(Some(answer));
}

fn send_reply(mut out: impl AsRawHandle + Write, answer: Answer) {
    let marker = match answer {
        Answer::Ready => READY,
        Answer::Retained => RETAINED,
    };
    if pipe(&out) && out.write_all(&marker).is_ok() {
        let _ = out.flush();
    }
}

/// Inspect just this child pipe without a blocking read or an orphaned
/// reader thread when a child hangs. No named endpoint is created.
fn acknowledged(out: &impl AsRawHandle) -> io::Result<Option<Answer>> {
    let mut bytes = [0u8; READY.len()];
    let (mut n, mut available) = (0, 0);
    // SAFETY: the output slice and both counts stay live, and its exact
    // capacity is passed to Windows. The pipe has only this reader.
    unsafe {
        PeekNamedPipe(
            HANDLE(out.as_raw_handle()),
            Some(bytes.as_mut_ptr().cast()),
            bytes.len() as u32,
            Some(&mut n),
            Some(&mut available),
            None,
        )?;
    }
    if available == 0 {
        return Ok(None);
    }
    if n as usize != READY.len() || available != n {
        return Err(io::ErrorKind::InvalidData.into());
    }
    match bytes {
        READY => Ok(Some(Answer::Ready)),
        RETAINED => Ok(Some(Answer::Retained)),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn wait(out: &impl AsRawHandle, cancel: &AtomicBool, until: Instant, mut running: impl FnMut() -> io::Result<bool>) -> io::Result<Answer> {
    while Instant::now() < until && !cancel.load(Ordering::Relaxed) {
        if !running()? {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if let Some(answer) = acknowledged(out)? {
            return Ok(answer);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Err(io::ErrorKind::TimedOut.into())
}

fn own_command() -> io::Result<(Command, local::Pinned)> {
    let exe = std::env::current_exe()?;
    if !exe.is_absolute() || !exe.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // Never interpret a document name as an executable, an argument, or a shell command.
    let pin = local::pin(&exe)?;
    let mut command = Command::new(&exe);
    command.args(["--new-window", FROM_TAB]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    Ok((command, pin))
}

fn settled(t: &Tab) -> bool {
    let b = &t.buf;
    (b.state == State::Ready || (b.state == State::ReadOnly && b.doc.snapshot().len() > SMALL_FILE))
        && b.parked.is_none()
        && t.can_start(Act::Separate)
        && !b.guessing
        && !b.copy_asked
        && !b.confirm_original
        && b.external.is_none()
        && !b.temporary_file()
        && b.fixed.is_none()
        && !b.doc.dirty()
        && b.source.index().is_some()
        && b.doc.snapshot().newlines().is_some()
        && t.view.comp.is_none()
        && t.view.queue.is_empty()
        && t.view.top.max(t.view.caret).max(t.view.anchor) <= b.doc.snapshot().len()
        && b.stamp.is_some_and(|s| s.len == b.doc.snapshot().len() && s.identity.is_some())
}

#[derive(PartialEq)]
struct Origin {
    entry: Entry,
    token: u64,
    revision: u64,
    opening: u64,
    location_ticket: u64,
    history: u64,
    start: u64,
    local_only: bool,
    locked: bool,
    read_only: bool,
}

impl Origin {
    fn capture(t: &Tab) -> Option<Self> {
        if !settled(t) {
            return None;
        }
        let mut entry = t.session_entry().ok()??;
        entry.local_only = true;
        local_name(&entry)?;
        let b = &t.buf;
        Some(Self {
            entry,
            token: b.token,
            revision: b.doc.revision(),
            opening: b.opening,
            location_ticket: b.location_ticket,
            history: b.doc.history_bytes(),
            start: b.start,
            local_only: b.local_only,
            locked: b.locked,
            read_only: b.read_only,
        })
    }

    fn encode(&self) -> io::Result<Vec<u8>> {
        let mut bytes = vec![u8::from(self.read_only), self.start.try_into().map_err(|_| io::ErrorKind::InvalidInput)?];
        bytes.extend(Session { tabs: vec![self.entry.clone()], ..Default::default() }.encode()?);
        Ok(bytes)
    }

    /// The reading holds nobody off, and the stamp on both sides of it tells
    /// of a change. The pin before it refuses a file that is being written.
    fn checked(&self, snap: &Snapshot, cancel: &AtomicBool, until: Option<Instant>) -> io::Result<()> {
        let path = local_name(&self.entry).ok_or(io::ErrorKind::InvalidInput)?;
        let stamp = self.entry.stamp.ok_or(io::ErrorKind::InvalidInput)?.into();
        // A clean, saved piece tree can differ from its original Source.
        if pinned(&self.entry)?.file().metadata()?.permissions().readonly() != self.locked
            || !same_saved(snap, path, stamp, cancel, until)?
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(())
    }

    /// The child that has loaded the file. An error says whether a window of it
    /// may be open all the same.
    fn launch(&self, snap: Snapshot, cancel: &AtomicBool, until: Instant) -> Result<Child, bool> {
        let data = self.encode().map_err(|_| false)?;
        self.checked(&snap, cancel, Some(until)).map_err(|_| false)?;
        drop(snap);
        if Instant::now() >= until || cancel.load(Ordering::Relaxed) {
            return Err(false);
        }
        let (mut command, executable) = own_command().map_err(|_| false)?;
        let mut child = command.spawn().map_err(|_| false)?;
        drop(executable);
        match self.confirm(&mut child, data, cancel, until) {
            Ok(()) => Ok(child),
            // It answered: the window is showing the file and stays.
            Err(true) => Err(true),
            Err(false) => Err(!stop(&mut child)),
        }
    }

    /// An error says whether the child has answered.
    fn confirm(&self, child: &mut Child, data: Vec<u8>, cancel: &AtomicBool, until: Instant) -> Result<(), bool> {
        let mut input = child.stdin.take().ok_or(false)?;
        background::spawn(move || {
            let _ = input.write_all(&data);
        })
        .map_err(|_| false)?;
        let out = child.stdout.take().ok_or(false)?;
        match wait(&out, cancel, until, || Ok(child.try_wait()?.is_none())) {
            Ok(Answer::Ready) => {}
            Ok(Answer::Retained) => return Err(true),
            // Either answer may have crossed the deadline.
            Err(_) => return Err(matches!(acknowledged(&out), Ok(Some(_)))),
        }
        // The last check, short enough to hold writers off.
        match pinned(&self.entry).and_then(|pin| Ok(pin.file().metadata()?.permissions().readonly())) {
            Ok(readonly) if readonly == self.locked => Ok(()),
            _ => Err(true),
        }
    }
}

struct Search {
    process: u32,
    found: Option<HWND>,
}

/// SAFETY: only `main_window` passes this, with its own `Search` as `data`.
unsafe extern "system" fn of_process(h: HWND, data: LPARAM) -> BOOL {
    // SAFETY: see above; the value outlives the enumeration.
    let search = unsafe { &mut *(data.0 as *mut Search) };
    let (mut process, mut class) = (0, [0u16; 32]);
    // SAFETY: both outputs are live, and the slice carries its own length.
    let n = unsafe {
        GetWindowThreadProcessId(h, Some(&mut process));
        GetClassNameW(h, &mut class)
    };
    if process == search.process && String::from_utf16_lossy(&class[..n.max(0) as usize]) == crate::window::CLASS {
        search.found = Some(h);
        return false.into();
    }
    true.into()
}

fn main_window(process: u32) -> Option<HWND> {
    let mut search = Search { process, found: None };
    // SAFETY: the callback only uses the value passed here. Stopping early
    // is reported as an error, which says nothing.
    let _ = unsafe { EnumWindows(Some(of_process), LPARAM(&mut search as *mut Search as isize)) };
    search.found
}

/// Ends a child that never confirmed. One that has a window is asked to close,
/// so that anything typed into it is asked about, not lost. True once it is gone.
fn stop(child: &mut Child) -> bool {
    match main_window(child.id()) {
        // SAFETY: a plain message without pointers to a window of our child.
        Some(h) => drop(unsafe { PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0)) }),
        None => drop(child.kill()),
    }
    let until = Instant::now() + CLOSING;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) if Instant::now() < until => std::thread::sleep(Duration::from_millis(10)),
            _ => return false,
        }
    }
}

impl App {
    fn window_busy(&self, id: u64) -> bool {
        self.quit
            || self.round.is_some()
            || self.leaving.is_some()
            || self.saves.is_some()
            || self.journal.manual_writing()
            || self.being_asked(id)
    }

    pub(crate) fn separate_window(&mut self, moving: bool) {
        if cfg!(feature = "bench") {
            self.tab_mut().buf.message = BENCH.into();
            return;
        }
        if self.window_busy(self.id()) {
            self.tab_mut().buf.message = FAILED.into();
            return;
        }
        let Some(origin) = Origin::capture(self.tab()) else {
            self.tab_mut().buf.message = SAVE_FIRST.into();
            return;
        };
        if STARTING.swap(true, Ordering::AcqRel) {
            self.tab_mut().buf.message = "正在等候新視窗，請稍後再試。".into();
            return;
        }
        let guard = Starting;
        let t = self.tab();
        let (id, snap, cancel) = (t.id, t.buf.doc.snapshot().clone(), t.buf.cancel.clone());
        self.tab_mut().buf.message = "正在核對新視窗的檔案…".into();
        let until = Instant::now() + WAIT;
        let started = background::spawn(move || {
            // No file is held while waiting for the child or the window.
            let child = origin.launch(snap, &cancel, until);
            guard.deliver(id, origin, moving, until, child);
        });
        if started.is_err() {
            self.tab_mut().buf.message = FAILED.into();
        }
    }

    fn finish_window(&mut self, i: usize, origin: Origin, moving: bool, confirmed: bool) {
        let busy = self.window_busy(self.tabs[i].id);
        let t = &mut self.tabs[i];
        let unchanged = Origin::capture(t).is_some_and(|mut now| {
            // Navigation after requesting a second view does not undo the
            // open. A move must still match every field before closing.
            if !moving {
                now.location_ticket = origin.location_ticket;
                now.entry.top = origin.entry.top;
                now.entry.caret = origin.entry.caret;
                now.entry.anchor = origin.entry.anchor;
                now.entry.x = origin.entry.x;
            }
            now == origin
        });
        if !confirmed || busy || !unchanged {
            t.buf.message = UNCERTAIN.into();
        } else if moving {
            let tab = t.id;
            self.close_tab(tab);
        } else {
            t.buf.message = "已在新視窗開啟".into();
        }
    }
}

#[cfg(test)]
mod tests;
