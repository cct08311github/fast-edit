//! A separate window gets one saved, local file. Only the child we started
//! can confirm its load on this process's private stdout pipe.
use crate::app::{deliver, App};
use crate::background;
use crate::files::Stamp;
use crate::instance::{local, same_saved};
use crate::tab::{State, Tab, Version};
use fastedit_core::session::{Entry, Session};
use fastedit_core::{Snapshot, SMALL_FILE};
use std::io::{self, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
use windows::Win32::System::Pipes::PeekNamedPipe;

pub(crate) const FROM_TAB: &str = "--from-tab";
pub(crate) const BENCH: &str = "量測版不支援在新視窗開啟檔案，請使用一般版。";
const SAVE_FIRST: &str = "請先將檔案儲存到本機一般資料夾，再於新視窗開啟。";
const UNCERTAIN: &str = "無法核對新視窗中的檔案與原頁籤相同，已保留原頁籤。";
const WAIT: Duration = Duration::from_secs(30);
const READY: [u8; 3] = *b"FE1";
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

pub(crate) struct Request {
    entry: Entry,
    read_only: bool,
    start: u64,
    tab: u64,
}

fn local_name(e: &Entry) -> Option<&Path> {
    let name = e.path.as_deref()?;
    let path = Path::new(name);
    (e.local_only && !name.starts_with('\\') && path.is_absolute() && fast_protocol::is_path_accepted(name)).then_some(path)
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
    if entry.backup.is_some() || entry.enc.is_none() || entry.confirm_original || entry.stamp?.identity.is_none() {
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
            return;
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
            || b.start != request.start
            || b.stamp.map(Into::into) != e.stamp
            || b.path.as_deref() != local_name(e)
            || Some(b.doc.snapshot().enc) != e.enc
            || e.digest.is_some_and(|d| b.digest != Some(d))
            || (t.view.top, t.view.caret, t.view.anchor, t.view.x) != (e.top, e.caret, e.anchor, e.x)
        {
            return;
        }
        self.tabs[i].buf.crlf = e.crlf;
        // No file name, metadata, fingerprint, or text is ever returned.
        reply();
    }
}

#[cfg(not(test))]
fn reply() {
    let _ = background::spawn(|| send_reply(io::stdout()));
}

#[cfg(test)]
fn reply() {
    tests::REPLY.set(true);
}

fn send_reply(mut out: impl AsRawHandle + Write) {
    if pipe(&out) && out.write_all(&READY).is_ok() {
        let _ = out.flush();
    }
}

/// Inspect just this child pipe without a blocking read or an orphaned
/// reader thread when a child hangs. No named endpoint is created.
fn acknowledged(out: &impl AsRawHandle) -> io::Result<bool> {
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
        return Ok(false);
    }
    if n as usize != READY.len() || available != n || bytes != READY {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(true)
}

fn wait(out: &impl AsRawHandle, cancel: &AtomicBool, until: Instant, mut running: impl FnMut() -> io::Result<bool>) -> io::Result<()> {
    while Instant::now() < until && !cancel.load(Ordering::Relaxed) {
        if !running()? {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if acknowledged(out)? {
            return Ok(());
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
        && b.wanted.is_none()
        && !b.restoring
        && !b.guessing
        && !b.saving
        && b.saving_to.is_none()
        && b.after.is_none()
        && !b.copy_asked
        && !b.comparing
        && b.changing.is_none()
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

    fn checked(&self, snap: &Snapshot, cancel: &AtomicBool) -> io::Result<local::Pinned> {
        let path = local_name(&self.entry).ok_or(io::ErrorKind::InvalidInput)?;
        let stamp = self.entry.stamp.ok_or(io::ErrorKind::InvalidInput)?.into();
        // Deny renames, reparse-point swaps and writes through the handoff.
        // A clean, saved piece tree can differ from its original Source.
        let pin = pinned(&self.entry)?;
        if pin.file().metadata()?.permissions().readonly() != self.locked || !same_saved(snap, path, stamp, cancel)? {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(pin)
    }

    fn launch(&self, snap: Snapshot, cancel: &AtomicBool, until: Instant) -> io::Result<(Child, local::Pinned)> {
        let data = self.encode()?;
        let pin = self.checked(&snap, cancel)?;
        drop(snap);
        if Instant::now() >= until || cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let (mut command, executable) = own_command()?;
        let mut child = command.spawn()?;
        drop(executable);
        let mut input = child.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        background::spawn(move || {
            let _ = input.write_all(&data);
        })?;
        let out = child.stdout.take().ok_or(io::ErrorKind::BrokenPipe)?;
        wait(&out, cancel, until, || Ok(child.try_wait()?.is_none()))?;
        let path = local_name(&self.entry).ok_or(io::ErrorKind::InvalidInput)?;
        let stamp = self.entry.stamp.ok_or(io::ErrorKind::InvalidInput)?.into();
        if Stamp::probe(path, true)? != stamp
            || Stamp::of(pin.file())? != stamp
            || pin.file().metadata()?.permissions().readonly() != self.locked
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok((child, pin))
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
            self.tab_mut().buf.message = UNCERTAIN.into();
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
            let _guard = guard;
            let (mut child, pin) = origin.launch(snap, &cancel, until).ok().unzip();
            let (tx, rx) = mpsc::sync_channel(1);
            deliver(id, Version::Any, move |a, i| {
                let confirmed = Instant::now() < until && child.as_mut().is_some_and(|child| matches!(child.try_wait(), Ok(None)));
                a.finish_window(i, origin, moving, confirmed);
                let _ = tx.send(());
            });
            // Release handles on the worker, even if the window cannot answer.
            let _ = rx.recv_timeout(until.saturating_duration_since(Instant::now()));
            drop(pin);
        });
        if started.is_err() {
            self.tab_mut().buf.message = UNCERTAIN.into();
        }
    }

    fn finish_window(&mut self, i: usize, origin: Origin, moving: bool, confirmed: bool) {
        let busy = self.window_busy(self.tabs[i].id);
        let t = &mut self.tabs[i];
        if !confirmed || busy || Origin::capture(t).as_ref() != Some(&origin) {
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
