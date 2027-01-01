//! Commands on the text: moving, selecting, editing and copying, in one view.
#[cfg(test)]
mod unicode;
#[cfg(test)]
mod paste;
#[cfg(test)]
mod queued;
#[cfg(test)]
mod copying;

use crate::app::{deliver, App, Ask, Modal};
use crate::background;
use crate::tab::{State, Version};
use crate::text::{self, class};
use crate::view::{Pane, Point, Shift, Span, UI};
use crate::window::ClipboardWrite;
#[cfg(not(test))]
use crate::window::{clipboard_sequence, set_clipboard_if};
#[cfg(test)]
use copying::{clipboard_sequence, set_clipboard_if};
use fastedit_core::{EditKind, Enc, Snapshot};
use std::borrow::Cow;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// Clipboard limit; more would need several times this much memory.
const COPY_MAX: u64 = 100 * 1024 * 1024;
const COPY_ASYNC: u64 = 1 << 20;
const COPYING: &str = "正在複製…";
const CUTTING: &str = "正在剪下…";

thread_local! {
    // All tabs submit copies and receive their results on one window thread.
    static LAST_COPY: std::cell::Cell<CopyTicket> = const {
        std::cell::Cell::new(CopyTicket { serial: 0, tab: 0, state: CopyState::Done })
    };
}

#[derive(Clone, Copy)]
struct CopyTicket {
    serial: u64,
    tab: u64,
    state: CopyState,
}

#[derive(Clone, Copy)]
enum CopyState {
    Done,
    Queued,
    // Only a reply for this content token could still replace the clipboard.
    Reading { token: u64, cut: bool },
}

impl CopyTicket {
    fn start(tab: u64, state: CopyState) -> Self {
        let ticket = Self { serial: LAST_COPY.get().serial.wrapping_add(1), tab, state };
        LAST_COPY.set(ticket);
        ticket
    }

    fn done(self) {
        LAST_COPY.set(Self { state: CopyState::Done, ..self });
    }
}

struct CopyRequest {
    a: u64,
    b: u64,
    token: u64,
    revision: u64,
    cut: bool,
    sequence: Option<u32>,
}

/// Up to this many bytes of clipboard are pasted at once; more is made ready elsewhere.
const PASTE_NOW: usize = 1 << 20;
const UNPAIRED: &str = "剪貼簿文字含有不成對的代理字元，沒有貼上";

/// Typed or pasted text as the document's bytes, its line breaks the document's own.
fn encoded(enc: Enc, eol: &str, s: &str) -> Result<Vec<u8>, String> {
    let s = if s.contains(['\r', '\n']) {
        Cow::Owned(s.replace("\r\n", "\n").replace('\r', "\n").replace('\n', eol))
    } else {
        Cow::Borrowed(s)
    };
    enc.encode(&s).map_err(|ch| format!("{} 沒有「{ch}」這個字", enc.name()))
}

/// A large paste being made ready on another thread. It stays at the head of the
/// queue, so that what is done next follows it.
pub struct Pasting {
    ticket: u64,
    /// Kept for `App::rescue_typing`.
    pub(crate) units: Arc<Vec<u16>>,
    /// What the bytes are converted for.
    enc: Enc,
    eol: &'static str,
    ready: Option<Result<Vec<u8>, String>>,
    stop: Stop,
}

/// Set once the paste is given up, however its command goes.
#[derive(Default)]
struct Stop(Arc<AtomicBool>);

impl Drop for Stop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Map a click through a conversion by matching the text before it on
/// the same line. Never scan a whole long line on the window thread.
/// None requests a page retry, Err means we cannot prove the position.
fn converted_point(from: &Snapshot, to: &Snapshot, at: u64) -> Option<Result<u64, ()>> {
    let (Some(old), Some(new)) = (from.format(), to.format()) else { return Some(Err(())) };
    if from.newlines() != to.newlines() || from.newlines().is_none()
        || from.base().zip(to.base()).is_none_or(|(a, b)| std::sync::Arc::ptr_eq(a, b)) {
        return Some(Err(()));
    }
    let line = from.line_of(at, UI)?;
    let first = from.line_start(line, UI)?.max(old.start);
    let next = to.line_start(line, UI)?.max(new.start);
    if at < first || at - first > 4 * fastedit_core::rows::CUT {
        return Some(Err(()));
    }
    let prefix = from.enc.decode(&from.read(first, at, UI)?).text;
    let end = next.saturating_add(4 * prefix.len() as u64).min(to.len());
    let dest = to.enc.decode(&to.read(next, end, UI)?);
    if !dest.text.starts_with(&prefix) {
        return Some(Err(()));
    }
    Some(Ok(next + dest.offsets[prefix.len()] as u64))
}

/// CF_UNICODETEXT ends at the first NUL. Cutting is destructive, so
/// also reject replacement characters and aliases that cannot round-trip.
fn clipboard_text(enc: Enc, bytes: &[u8], cut: bool) -> Result<Vec<u16>, &'static str> {
    let mut rest = bytes;
    let mut text = Vec::with_capacity(bytes.len() / enc.unit());
    while !rest.is_empty() {
        let n = enc.snap(rest, rest.len().min(32 * 1024));
        let chunk = &rest[..n];
        let decoded = enc.decode(chunk).text;
        if decoded.contains(&0) {
            return Err("選取內容有 NUL，剪貼簿會截斷文字。沒有複製或剪下");
        }
        if cut && String::from_utf16(&decoded).ok().and_then(|s| enc.encode(&s).ok()).as_deref() != Some(chunk) {
            return Err("選取內容無法無損轉成剪貼簿文字，沒有剪下");
        }
        text.extend_from_slice(&decoded);
        rest = &rest[n..];
    }
    Ok(text)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Move {
    Left,
    Right,
    WordLeft,
    WordRight,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    DocHome,
    DocEnd,
}

pub enum Cmd {
    Move(Move, bool),
    /// Repeat each step with its own selection and page checks.
    Repeat(Move, bool, u8),
    /// The last accepted navigation command before the queue filled up.
    StopAfter(Box<Cmd>),
    Insert(String, EditKind),
    /// Clipboard text as Windows gave it.
    Paste(Arc<Vec<u16>>),
    /// What `Paste` turns into while a large text is converted.
    Pasting(Pasting),
    Backspace,
    Delete,
    Undo,
    Redo,
    Select(u64, u64),
    SelectAll,
    GotoLine(u64),
    Click { point: Point, extend: bool },
    Word(Point),
    Scroll(i64),
    ScrollTo(f64),
    Copy { cut: bool },
    /// A copy deferred for an earlier command, loading or a missing page.
    QueuedCopy { cut: bool, serial: u64, sequence: u32 },
    /// An in-flight cut owns its place until the clipboard write is settled.
    Cutting { serial: u64, token: u64 },
}

impl Cmd {
    fn wait_for_copy(&mut self, tab: u64) {
        if let Cmd::Copy { cut } = self {
            let ticket = CopyTicket::start(tab, CopyState::Queued);
            *self = Cmd::QueuedCopy { cut: *cut, serial: ticket.serial, sequence: clipboard_sequence() };
        }
    }

    fn queued_copy(&self) -> Option<u64> {
        match self {
            Cmd::QueuedCopy { serial, .. } => Some(*serial),
            Cmd::StopAfter(last) => last.queued_copy(),
            _ => None,
        }
    }

    fn point(&mut self) -> Option<&mut Point> {
        match self {
            Cmd::Click { point, .. } | Cmd::Word(point) => Some(point),
            Cmd::StopAfter(last) => last.point(),
            _ => None,
        }
    }

    pub(crate) fn changes_text(&self) -> bool {
        matches!(self, Cmd::Insert(..) | Cmd::Paste(_) | Cmd::Pasting(_) | Cmd::Backspace | Cmd::Delete
            | Cmd::Copy { cut: true } | Cmd::QueuedCopy { cut: true, .. } | Cmd::Cutting { .. } | Cmd::Undo | Cmd::Redo)
    }
}

/// The keys that are part of editing rather than commands: moving the caret, selecting
/// with shift, and scrolling.
pub fn editing_key(vk: VIRTUAL_KEY, ctrl: bool, shift: bool) -> Option<Cmd> {
    let m = match (vk, ctrl) {
        (VK_UP, true) => return Some(Cmd::Scroll(-1)),
        (VK_DOWN, true) => return Some(Cmd::Scroll(1)),
        (VK_LEFT, false) => Move::Left,
        (VK_LEFT, true) => Move::WordLeft,
        (VK_RIGHT, false) => Move::Right,
        (VK_RIGHT, true) => Move::WordRight,
        (VK_UP, false) => Move::Up,
        (VK_DOWN, false) => Move::Down,
        // With Ctrl these two move between tabs.
        (VK_PRIOR, false) => Move::PageUp,
        (VK_NEXT, false) => Move::PageDown,
        (VK_HOME, false) => Move::Home,
        (VK_END, false) => Move::End,
        (VK_HOME, true) => Move::DocHome,
        (VK_END, true) => Move::DocEnd,
        _ => return None,
    };
    Some(Cmd::Move(m, shift))
}

/// Lets go of a command that is done with. A large paste stops being made ready
/// at once, and its buffers are freed away from the screen.
fn discard(c: Cmd) {
    if let Cmd::Pasting(p) = &c {
        p.stop.0.store(true, Ordering::Relaxed);
        background::release(c);
    }
}

/// If a queued click has no reliable destination, the window must
/// rescue pending text before any more commands can run in this tab.
#[must_use = "rescue pending text if the destination is unknown"]
pub(crate) enum Input {
    Normal,
    Rescue,
}

/// A queued insertion already owns the text. An IME must not retain a
/// second copy of it as preedit just because the revision has not changed.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Insertion {
    Rejected,
    Queued,
    Applied,
}

impl App {
    /// Follow only the newest operation, never an abandoned queue in another tab.
    fn copying_tab(&self, ticket: CopyTicket) -> Option<usize> {
        if matches!(ticket.state, CopyState::Done) {
            return None;
        }
        let i = self.at(ticket.tab)?;
        let t = &self.tabs[i];
        match ticket.state {
            CopyState::Queued => t.view.queue.iter().any(|c| c.queued_copy() == Some(ticket.serial)).then_some(i),
            CopyState::Reading { token, cut } => {
                let waiting = matches!(t.view.queue.front(), Some(Cmd::Cutting { serial, .. }) if *serial == ticket.serial);
                (t.is(Version::Content(token)) && (!cut || waiting)).then_some(i)
            }
            CopyState::Done => None,
        }
    }

    /// Once the cut is done the clipboard is free, even if dependent input still needs a page.
    /// Only retry the original queue. A replacement document has a different content token.
    pub(crate) fn pump_after_cut(&mut self) {
        if self.after_cut.is_empty() {
            return;
        }
        for (tab, token) in std::mem::take(&mut self.after_cut) {
            let Some(i) = self.at(tab) else { continue };
            if !self.tabs[i].is(Version::Content(token)) || self.tabs[i].view.queue.is_empty() {
                continue;
            }
            self.after_cut.push((tab, token));
            if i != self.active {
                self.drain_background(i);
            }
        }
    }

    /// The page may arrive with the destination tab already on screen.
    pub(crate) fn pump_copy(&mut self) {
        let ticket = LAST_COPY.get();
        if !matches!(ticket.state, CopyState::Queued) || ticket.tab == self.id() {
            return;
        }
        let Some(i) = self.copying_tab(ticket) else {
            ticket.done();
            return;
        };
        self.drain_background(i);
    }

    fn drain_background(&mut self, i: usize) {
        self.in_background(|a| {
            if matches!(a.pane(i).drain(), Input::Rescue) {
                a.rescue_typing(i);
            }
            a.trim_undo();
            a.count_lines();
        });
    }

    /// Check before opening the shared clipboard, including copies in other tabs.
    /// Do not paste automatically into a destination that may change while waiting.
    pub(crate) fn ready_for_paste(&mut self) -> bool {
        if self.copying_tab(LAST_COPY.get()).is_some() {
            self.tab_mut().buf.message = "複製或剪下期間按了貼上，本次未貼上。請確認剪貼簿內容後再試".into();
            return false;
        }
        true
    }

    /// Deliver only to the command that requested the bytes. A newer copy
    /// may already have retired the cut, even in another tab.
    fn copy_ready(
        &mut self,
        i: usize,
        ticket: CopyTicket,
        request: CopyRequest,
        read: std::io::Result<Result<Vec<u16>, &'static str>>,
    ) {
        let mut p = self.pane(i);
        let cut = request.cut;
        if cut && !matches!(p.view.queue.front(), Some(Cmd::Cutting { serial, .. }) if *serial == ticket.serial) {
            return;
        }
        let latest = LAST_COPY.get();
        if latest.serial != ticket.serial {
            if cut {
                // Retire it exactly as if a key had pumped the queue first.
                if matches!(p.drain(), Input::Rescue) {
                    self.rescue_typing(i);
                }
            } else if latest.tab != ticket.tab && matches!(p.buf.message.as_str(), COPYING | CUTTING) {
                p.buf.message = "已有較新的剪貼簿操作，本次沒有複製或剪下".into();
            }
            return;
        }
        ticket.done();
        if cut {
            p.view.queue.pop_front();
        }
        let outcome = match read {
            Ok(t) => p.copied(t, request),
            Err(e) => {
                crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, e.raw_os_error());
                p.copy_failed(cut, "讀取失敗，沒有複製")
            }
        };
        if cut && (matches!(outcome, Input::Rescue) || matches!(p.drain(), Input::Rescue)) {
            self.rescue_typing(i);
        }
    }

    /// The text of a large paste has been converted. The command it belongs to is gone
    /// if the paste was cancelled or the document replaced.
    fn pasted(&mut self, i: usize, ticket: u64, ready: Result<Vec<u8>, String>) {
        let waiting = self.tabs[i].view.queue.iter_mut().find_map(|c| match c {
            Cmd::Pasting(p) if p.ticket == ticket => Some(p),
            _ => None,
        });
        match waiting {
            Some(p) => {
                p.ready = Some(ready);
                if matches!(self.pane(i).drain(), Input::Rescue) {
                    self.rescue_typing(i);
                }
            }
            None => background::release(ready),
        }
    }

    /// Escape: stop preparation and protect edits that depended on this paste.
    pub fn cancel_paste(&mut self) -> bool {
        let t = self.tab_mut();
        let Some(at) = t.view.queue.iter().position(|c| matches!(c, Cmd::Pasting(_))) else { return false };
        if let Some(c) = t.view.queue.remove(at) {
            discard(c);
        }
        if matches!(self.here().input_failed("已取消貼上".into()), Input::Rescue) {
            self.rescue_typing(self.active);
        } else {
            self.pump();
        }
        true
    }
}

impl Pane<'_> {
    #[cfg(test)]
    pub(crate) fn push(&mut self, c: Cmd) {
        assert!(matches!(self.submit(c), Input::Normal));
    }

    #[cfg(test)]
    pub(crate) fn pump(&mut self) {
        assert!(matches!(self.drain(), Input::Normal));
    }

    pub(crate) fn submit(&mut self, c: Cmd) -> Input {
        self.submit_tracking(c, &mut Insertion::Rejected)
    }

    pub(crate) fn submit_tracking(&mut self, mut c: Cmd, result: &mut Insertion) -> Input {
        if self.buf.changing_attribute() && c.changes_text() {
            self.buf.message = "正在切換 Windows 唯讀屬性，暫時不能編輯".into();
            return Input::Normal;
        }
        // Only the latest drag position matters; wheel steps add up.
        match (self.view.queue.back_mut(), &c) {
            (Some(last @ Cmd::Move(..)), Cmd::Move(m, extend))
                if self.buf.state != State::Ready && matches!(&*last, Cmd::Move(old, e) if old == m && e == extend) =>
            {
                *last = Cmd::Repeat(*m, *extend, 2);
                return self.drain();
            }
            (Some(Cmd::Repeat(old, e, n)), Cmd::Move(m, extend))
                if self.buf.state != State::Ready && old == m && e == extend && *n < 64 =>
            {
                *n += 1;
                return self.drain();
            }
            (Some(last @ Cmd::Click { extend: true, .. }), Cmd::Click { extend: true, .. }) => {
                *last = c;
                return Input::Normal;
            }
            (Some(Cmd::ScrollTo(old)), Cmd::ScrollTo(new)) => {
                *old = *new;
                return Input::Normal;
            }
            (Some(Cmd::Scroll(old)), Cmd::Scroll(new)) => {
                *old = old.saturating_add(*new);
                if *old == 0 {
                    self.view.queue.pop_back();
                }
                return Input::Normal;
            }
            _ => {}
        }
        if self.view.queue.len() >= 64 && self.buf.state != State::Ready && !c.changes_text() && !self.view.pending_edits() {
            // Do not guess which earlier move or copy is dispensable. Keep
            // all accepted commands and rescue text typed past this point.
            if !matches!(self.view.queue.back(), Some(Cmd::StopAfter(_))) {
                if let Some(last) = self.view.queue.pop_back() {
                    self.view.queue.push_back(Cmd::StopAfter(Box::new(last)));
                    let why = "等待載入期間的操作過多，無法繼續定位。後續操作已停止，等待中的新輸入將另存於未儲存頁籤。";
                    self.modals.push_back(Modal { tab: self.tab, ask: Ask::Error(why.into()), background: true });
                }
            }
            return self.drain();
        }
        if !self.view.queue.is_empty() || self.buf.parked.is_some() {
            c.wait_for_copy(self.tab);
        }
        self.view.queue.push_back(c);
        *result = Insertion::Queued;
        self.drain_tracking(result)
    }
    /// Runs queued commands until one needs a page that is still being read.
    pub(crate) fn drain(&mut self) -> Input {
        self.drain_tracking(&mut Insertion::Queued)
    }

    fn drain_tracking(&mut self, result: &mut Insertion) -> Input {
        self.clicks = None;
        if self.buf.parked.is_some() {
            return Input::Normal;
        }
        while let Some(mut c) = self.view.queue.pop_front() {
            let mut inserted = false;
            let Some(done) = self.run(&mut c, &mut inserted) else {
                c.wait_for_copy(self.tab);
                self.view.queue.push_front(c);
                break;
            };
            if let Some(serial) = c.queued_copy() {
                let ticket = LAST_COPY.get();
                if ticket.serial == serial && matches!(ticket.state, CopyState::Queued) {
                    ticket.done();
                }
            }
            // A newly submitted insertion is always the last item. Only
            // consuming it can replace Queued, never an earlier revision.
            if self.view.queue.is_empty() {
                *result = if inserted { Insertion::Applied } else { Insertion::Rejected };
            }
            // A move to the first byte still overrides the old reload
            // position, even after a paint and further queued typing.
            if !c.changes_text() && !matches!(c, Cmd::Copy { .. } | Cmd::QueuedCopy { .. }) {
                self.view.reload_position = false;
            }
            discard(c);
            match done {
                Input::Normal => *self.blink = true,
                Input::Rescue => return Input::Rescue,
            }
        }
        if self.view.queue.is_empty() {
            self.after_cut.retain(|&(tab, _)| tab != self.tab);
        }
        Input::Normal
    }

    fn go(&mut self, to: u64, extend: bool) {
        self.view.caret = to.clamp(self.buf.start.min(self.snap().len()), self.snap().len());
        if !extend {
            self.view.anchor = self.view.caret;
        }
        self.view.reveal = true;
        self.buf.doc.break_group();
    }

    /// Whether the content may be changed now. `None` = still loading, try again.
    fn may_edit(&mut self) -> Option<bool> {
        if let Some(name) = self.buf.fixed {
            self.buf.message = format!("「{name}」是唯讀內容");
            return Some(false);
        }
        if self.buf.read_only || self.buf.locked {
            self.buf.message = "這份文件設為唯讀，未修改內容".into();
            return Some(false);
        }
        match self.buf.state {
            State::Ready => Some(true),
            State::Loading | State::Copying => None,
            State::Incomplete => {
                self.buf.message = "無法核對檔案，按 F5 重新載入後才能編輯".into();
                Some(false)
            }
            State::ReadOnly => {
                if !self.buf.copy_asked {
                    self.buf.copy_asked = true;
                    self.modals.push_back(Modal { tab: self.tab, ask: Ask::Copy, background: self.background });
                }
                None
            }
        }
    }
    /// Resolve every position before shifting any. A cache miss must
    /// leave both the edit and all clicks in the old coordinate system.
    fn resolve_clicks(&mut self) -> Option<()> {
        // Each pump only pops from the front. Scan once, even when a
        // lengthy load has left thousands of keys queued before a click.
        if self.clicks.is_none() {
            let n = self.view.queue.len();
            let mut clicks = Vec::new();
            for i in 0..n {
                if let Some(point) = self.view.queue[i].point() {
                    if let Point::Row { start, x } = *point {
                        let at = self.hit_byte(&Point::Row { start, x })?;
                        *self.view.queue[i].point()? = Point::tracked(at);
                    }
                    clicks.push(n - i);
                }
            }
            self.clicks = Some(clicks);
        }
        Some(())
    }

    fn shift_clicks(&mut self, span: Span, kind: EditKind) -> Option<()> {
        let doc = &self.buf.doc;
        let group = if span.0 < span.1 && doc.continues_group(span.0, span.1, kind) {
            Some((doc.history_target(true)?.0, doc.history_span(true)?))
        } else {
            None
        };
        let shift = Shift { revision: doc.revision(), span, group };
        if !self.view.queue.is_empty() {
            self.resolve_clicks()?;
            let n = self.view.queue.len();
            for &back in self.clicks.as_ref()? {
                if let Some(i) = n.checked_sub(back) {
                    self.view.queue[i].point()?.shift(shift);
                }
            }
        }
        self.view.before_splice(shift);
        Some(())
    }

    fn history_clicks(&mut self, undo: bool) -> Option<bool> {
        if let Some(span) = self.buf.doc.history_span(undo) {
            self.shift_clicks(span, EditKind::Single)?;
            return Some(true);
        }
        let n = self.view.queue.len();
        self.resolve_clicks()?;
        let doc = &self.buf.doc;
        let (id, target) = doc.history_target(undo)?;
        for &back in self.clicks.as_ref()? {
            let Some(i) = n.checked_sub(back) else { continue };
            let point = self.view.queue[i].point()?;
            let old = point.offset(doc.revision())?;
            let Point::Tracked { known, .. } = point else { return None };
            // Cache by destination without moving the current position.
            // Earlier pages may be evicted before the last one arrives.
            if known.contains_key(&id) {
                continue;
            }
            let Ok(at) = converted_point(doc.snapshot(), target, old)? else {
                self.buf.message = "無法核對點選位置，已取消這次復原或重做及後續操作，未變更文件".into();
                return Some(false);
            };
            known.insert(doc.revision(), old);
            known.insert(id, at);
        }
        // No splice can describe this change, even if it kept the
        // encoding. Retire the displayed geometry before swapping.
        self.view.forget_frame();
        Some(true)
    }

    /// None waits for a page. A rejected edit leaves the reason in the tab.
    fn edit(&mut self, a: u64, b: u64, text: &[u8], kind: EditKind) -> Option<bool> {
        if let Err(e) = self.buf.doc.check_edit(a, b, text) {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                return None;
            }
            self.buf.message = e.to_string();
            return Some(false);
        }
        if !self.snap().can_splice(a, b, text, UI)? {
            self.buf.message = "此修改會切斷或合併相鄰字元或換行，已保留原文".into();
            return Some(false);
        }
        self.apply_edit(a, b, text, kind)
    }

    /// The splice has already been checked against this revision. In
    /// particular a cut must not need the page cache again after publishing.
    fn apply_edit(&mut self, a: u64, b: u64, text: &[u8], kind: EditKind) -> Option<bool> {
        // A cut comes here directly after publishing the clipboard. Check
        // its range before moving even a single pending mouse position.
        if text.is_empty() {
            if let Err(e) = self.buf.doc.check_edit(a, b, text) {
                self.buf.message = e.to_string();
                return Some(false);
            }
        }
        self.shift_clicks((a, b, a + text.len() as u64), kind)?;
        if let Err(e) = self.buf.doc.try_edit(a, b, text, self.view.caret, kind) {
            self.buf.message = e.to_string();
            return Some(false);
        }
        // A new key can arrive before the status bar has even painted.
        if self.buf.message.ends_with("沒有貼上") || self.buf.message.ends_with("未輸入") {
            self.keep_input_warning();
        }
        self.buf.cancel_change();
        self.view.invalidate_find();
        self.view.caret = a + text.len() as u64;
        self.view.anchor = self.view.caret;
        self.view.goal_x = None;
        self.view.reveal = true;
        self.buf.message.clear();
        self.shrunk();
        Some(true)
    }
    fn shrunk(&mut self) {
        let len = self.snap().len();
        self.view.shrunk(len);
    }

    fn run(&mut self, c: &mut Cmd, inserted: &mut bool) -> Option<Input> {
        if !matches!(c, Cmd::Move(Move::Up | Move::Down | Move::PageUp | Move::PageDown, _)
            | Cmd::Repeat(Move::Up | Move::Down | Move::PageUp | Move::PageDown, ..)
            | Cmd::StopAfter(_) | Cmd::Scroll(_) | Cmd::ScrollTo(_)) {
            self.view.goal_x = None;
        }
        let (a, b) = self.view.selection();
        match c {
            Cmd::Move(m, extend) => self.travel(*m, *extend)?,
            Cmd::Repeat(m, extend, left) => {
                while *left > 0 {
                    self.travel(*m, *extend)?;
                    *left -= 1;
                }
            }
            Cmd::StopAfter(last) => {
                if matches!(self.run(last, inserted)?, Input::Normal) && self.buf.message.is_empty() {
                    self.buf.message = "等待載入期間的操作過多，後續操作已停止".into();
                }
                return Some(Input::Rescue);
            }
            Cmd::Insert(s, kind) => {
                let kind = if a == b { *kind } else { EditKind::Single };
                if self.may_edit()? {
                    match encoded(self.enc(), self.eol(), s) {
                        Ok(t) => *inserted = self.edit(a, b, &t, kind)?,
                        Err(why) => self.buf.message = why,
                    }
                }
                if !*inserted {
                    return Some(self.input_failed(format!("{}，未輸入", self.buf.message)));
                }
            }
            Cmd::Paste(units) => {
                if units.first().is_none_or(|&u| u == 0) {
                    return Some(self.input_failed("剪貼簿沒有文字，沒有貼上".into()));
                }
                if !self.may_edit()? {
                    return Some(self.input_failed(format!("{}，沒有貼上", self.buf.message)));
                }
                if units.len() > PASTE_NOW / 2 {
                    return Some(self.prepare_paste(units.clone()));
                }
                let Some(s) = text::pasted(units) else {
                    return Some(self.input_failed(UNPAIRED.into()));
                };
                let ready = encoded(self.enc(), self.eol(), &s);
                return self.paste_ready(a, b, &ready, inserted);
            }
            Cmd::Pasting(p) => {
                let ready = p.ready.as_ref()?;
                if !self.may_edit()? {
                    return Some(self.input_failed(format!("{}，沒有貼上", self.buf.message)));
                }
                if (p.enc, p.eol) != (self.enc(), self.eol()) {
                    return Some(self.input_failed("貼上期間編碼或換行已改變，沒有貼上".into()));
                }
                return self.paste_ready(a, b, ready, inserted);
            }
            Cmd::Backspace | Cmd::Delete => {
                if !self.may_edit()? {
                    return Some(Input::Normal);
                }
                if a != b {
                    self.edit(a, b, b"", EditKind::Single)?;
                } else if matches!(c, Cmd::Backspace) {
                    let p = self.left(a)?.max(self.buf.start);
                    if p < a {
                        self.edit(p, a, b"", EditKind::Deleting)?;
                    }
                } else {
                    let n = self.right(a)?;
                    if n > a {
                        self.edit(a, n, b"", EditKind::Deleting)?;
                    }
                }
            }
            Cmd::Undo | Cmd::Redo => {
                if self.buf.read_only || self.buf.locked || self.buf.fixed.is_some() || self.buf.state == State::ReadOnly {
                    self.buf.message = "唯讀文件不能復原或重做".into();
                    return Some(Input::Normal);
                }
                if self.buf.state != State::Ready {
                    self.buf.message = "文件尚未就緒，不能復原或重做".into();
                    return Some(Input::Normal);
                }
                let undo = matches!(c, Cmd::Undo);
                if self.buf.doc.history_target(undo).is_none() {
                    self.buf.message = if undo { "沒有可復原的步驟" } else { "沒有可重做的步驟" }.into();
                    if self.buf.converting() {
                        self.buf.message.push_str("，轉換仍在進行");
                    }
                    return Some(Input::Normal);
                }
                let clicks = self.history_clicks(undo);
                if clicks == Some(false) {
                    return Some(Input::Rescue);
                }
                // A valid history step takes precedence even while it waits
                // for pages. An immediately rejected one changes nothing.
                self.buf.cancel_change();
                clicks?;
                let to = if undo { self.buf.doc.undo(self.view.caret) } else { self.buf.doc.redo(self.view.caret) };
                if to.is_some() {
                    self.buf.message.clear();
                    self.view.invalidate_find();
                    self.buf.follow_format(self.view);
                    self.shrunk();
                }
                match to {
                    Some(to) => self.go(to, false),
                    None => self.buf.message = if undo { "沒有可復原的步驟" } else { "沒有可重做的步驟" }.into(),
                }
            }
            Cmd::Select(a, b) => {
                self.go(*a, false);
                self.go(*b, true);
            }
            Cmd::SelectAll => {
                let all = self.snap().len();
                (self.view.anchor, self.view.caret) = (self.buf.start.min(all), all);
                self.buf.doc.break_group();
            }
            Cmd::GotoLine(n) => {
                let Some(total) = self.snap().newlines() else {
                    if self.buf.state == State::Loading || self.buf.lines_pending() {
                        self.buf.message = "行號計算中…".into();
                        return None;
                    }
                    self.buf.message = "目前無法取得行號，未跳轉".into();
                    return Some(Input::Normal);
                };
                let to = self.snap().line_start(n.saturating_sub(1).min(total), UI)?;
                self.buf.message.clear();
                self.go(to, false);
            }
            Cmd::Click { point, extend } => {
                self.align_top()?;
                let to = self.hit_byte(point)?;
                self.go(to, *extend);
                self.view.reveal = false;
            }
            Cmd::Word(point) => {
                self.align_top()?;
                let at = self.hit_byte(point)?;
                let r = self.row(self.snap().row_start(at, UI)?)?;
                let t = &r.text.dec.text;
                if !t.is_empty() {
                    let u = r.unit(at).min(t.len() - 1);
                    let word = text::word(t, u);
                    (self.view.anchor, self.view.caret) = (r.offset(word.start), r.offset(word.end));
                }
            }
            Cmd::Scroll(n) => self.scroll(n)?,
            Cmd::ScrollTo(f) => {
                let u = self.enc().unit() as u64;
                let p = (self.snap().len() as f64 * *f) as u64 / u * u;
                self.view.top = self.snap().row_start(p.min(self.snap().len()), UI)?;
                self.view.reveal = false;
            }
            Cmd::Cutting { serial, token } => {
                let ticket = LAST_COPY.get();
                if self.buf.token != *token {
                    // A replacement owns its own notices, never the old input.
                    return Some(if self.view.queue.iter().any(Cmd::changes_text) { Input::Rescue } else { Input::Normal });
                }
                if ticket.serial == *serial && matches!(ticket.state, CopyState::Reading { .. }) {
                    return None;
                }
                // A new cut after navigation can replace this one. Never
                // skip over typing that depends on the cancelled deletion.
                if ticket.tab == self.tab && matches!(ticket.state, CopyState::Queued)
                    && self.view.queue.iter().find(|c| c.changes_text()).and_then(Cmd::queued_copy) == Some(ticket.serial)
                {
                    return Some(Input::Normal);
                }
                return Some(self.copy_failed(true, "已有較新的剪貼簿操作，本次沒有複製或剪下"));
            }
            Cmd::Copy { .. } | Cmd::QueuedCopy { .. } => {
                let cut = matches!(c, Cmd::Copy { cut: true } | Cmd::QueuedCopy { cut: true, .. });
                let queued = if let Cmd::QueuedCopy { serial, sequence, .. } = c {
                    let ticket = LAST_COPY.get();
                    if ticket.serial != *serial || ticket.tab != self.tab || !matches!(ticket.state, CopyState::Queued)
                        || *sequence == 0 || *sequence != clipboard_sequence() {
                        return Some(self.copy_failed(cut, "剪貼簿已變更或無法核對，沒有複製或剪下"));
                    }
                    Some((ticket, *sequence))
                } else {
                    None
                };
                if a == b {
                    return Some(Input::Normal);
                }
                if b - a > COPY_MAX {
                    crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
                    return Some(self.copy_failed(cut, "選取範圍超過 100 MB，無法複製到剪貼簿"));
                }
                if cut && !self.may_edit()? {
                    return Some(self.copy_failed(true, self.buf.message.clone()));
                }
                let (snap, enc) = (self.snap().clone(), self.enc());
                let put = move |bytes: Vec<u8>, checked: bool| {
                    if checked {
                        clipboard_text(enc, &bytes, cut)
                    } else {
                        Err("無法安全刪除選取範圍，沒有複製，未剪下")
                    }
                };
                let tab = self.tab;
                let large = b - a >= COPY_ASYNC;
                let (ticket, sequence) = match queued {
                    Some((ticket, sequence)) => (ticket, Some(sequence)),
                    None => (CopyTicket::start(tab, CopyState::Done), large.then(clipboard_sequence)),
                };
                let request = CopyRequest { a, b, token: self.buf.token, revision: self.buf.doc.revision(), cut, sequence };
                if sequence == Some(0) {
                    crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
                    return Some(self.copy_failed(cut, "無法確認剪貼簿狀態，沒有複製或剪下"));
                } else if !large {
                    let bytes = snap.read(a, b, UI)?;
                    let checked = !cut || snap.can_splice(a, b, b"", UI)?;
                    if cut && checked {
                        self.resolve_clicks()?;
                    }
                    return Some(self.copied(put(bytes, checked), request));
                } else {
                    self.buf.message = if cut { CUTTING } else { COPYING }.into();
                    let token = request.token;
                    LAST_COPY.set(CopyTicket { state: CopyState::Reading { token, cut }, ..ticket });
                    let started = background::spawn(move || {
                        let mut v = vec![];
                        // Check both edges on the same immutable snapshot,
                        // off the UI thread. Even a fully evicted page can be read.
                        let t = snap.read_into(a, b, &mut v).map(|_| {
                            let checked = !cut || snap.can_splice(a, b, b"", fastedit_core::Access::Block) == Some(true);
                            put(v, checked)
                        });
                        // A parked or replaced document no longer owns even the
                        // progress notice. Discard its success and errors alike.
                        deliver(tab, Version::Content(token), move |app, i| app.copy_ready(i, ticket, request, t));
                        // A stale reply never runs the closure above. In tests,
                        // wait until the window has consumed it either way.
                        #[cfg(test)]
                        crate::window::post(|_| copying::FINISHED.set(copying::FINISHED.get() + 1));
                    });
                    if let Err(e) = started {
                        ticket.done();
                        crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, e.raw_os_error());
                        return Some(self.copy_failed(cut, format!("{e}沒有複製")));
                    }
                    if cut {
                        *c = Cmd::Cutting { serial: ticket.serial, token };
                        return None;
                    }
                }
            }
        }
        Some(Input::Normal)
    }

    fn eol(&self) -> &'static str {
        if self.snap().cr_only() { "\r" } else if self.buf.crlf { "\r\n" } else { "\n" }
    }

    /// Converts a large paste away from the screen, holding the queue until it is back.
    fn prepare_paste(&mut self, units: Arc<Vec<u16>>) -> Input {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let (ticket, tab) = (NEXT.fetch_add(1, Ordering::Relaxed), self.tab);
        let (enc, eol, text) = (self.enc(), self.eol(), units.clone());
        let stop = Stop::default();
        let given_up = stop.0.clone();
        let started = background::spawn(move || {
            if given_up.load(Ordering::Relaxed) {
                return;
            }
            let s = text::pasted(&text);
            if given_up.load(Ordering::Relaxed) {
                return;
            }
            let ready = match s {
                Some(s) => encoded(enc, eol, &s),
                None => Err("剪貼簿文字含有不成對的代理字元".into()),
            };
            drop(text);
            if given_up.load(Ordering::Relaxed) {
                return;
            }
            deliver(tab, Version::Any, move |app, i| app.pasted(i, ticket, ready));
        });
        match started {
            Ok(()) => {
                self.view.queue.push_front(Cmd::Pasting(Pasting { ticket, units, enc, eol, ready: None, stop }));
                self.buf.message = "正在貼上…（按 Esc 取消）".into();
                Input::Normal
            }
            Err(e) => {
                crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, e.raw_os_error());
                self.input_failed(format!("{e}，沒有貼上"))
            }
        }
    }

    fn paste_ready(&mut self, a: u64, b: u64, ready: &Result<Vec<u8>, String>, inserted: &mut bool) -> Option<Input> {
        let why = match ready {
            Ok(t) if t.is_empty() => "剪貼簿沒有文字".into(),
            Ok(t) if self.edit(a, b, t, EditKind::Single)? => {
                *inserted = true;
                return Some(Input::Normal);
            }
            Ok(_) => self.buf.message.clone(),
            Err(why) => why.clone(),
        };
        Some(self.input_failed(format!("{why}，沒有貼上")))
    }

    fn keep_input_warning(&mut self) {
        let why = &self.buf.message;
        if !self.modals.iter().any(|m| m.tab == self.tab && matches!(&m.ask, Ask::Error(s) if s == why)) {
            self.modals.push_back(Modal { tab: self.tab, ask: Ask::Error(why.clone()), background: true });
        }
    }

    // Only plain typing at an empty selection has a safe destination
    // after an insertion failed. Never undo an unrelated previous edit.
    fn input_failed(&mut self, why: String) -> Input {
        self.buf.message = why;
        if self.view.queue.is_empty() {
            return Input::Normal;
        }
        let rescue = self.view.queue.iter().any(Cmd::changes_text)
            && (self.view.anchor != self.view.caret
                || self.view.queue.iter().any(|c| !matches!(c, Cmd::Insert(..) | Cmd::Paste(_))));
        self.warn_after_failure(rescue)
    }

    fn copy_failed(&mut self, cut: bool, why: impl Into<String>) -> Input {
        self.buf.message = why.into();
        // Subsequent edits expect a successful deletion, even if the
        // selection has since collapsed. Navigation alone remains safe.
        if cut && self.view.queue.iter().any(Cmd::changes_text) {
            return self.warn_after_failure(true);
        }
        Input::Normal
    }

    fn warn_after_failure(&mut self, rescue: bool) -> Input {
        if rescue {
            self.buf.message.push_str("。為保留原文，已停止後續操作");
            if self.view.queue.iter().any(|c| matches!(c, Cmd::Insert(..) | Cmd::Paste(_) | Cmd::Pasting(_))) {
                self.buf.message.push_str("，等待中的文字會另存於未儲存頁籤");
            }
        }
        self.keep_input_warning();
        if rescue { Input::Rescue } else { Input::Normal }
    }

    /// Puts text on the clipboard; what is cut goes away only after that worked.
    fn copied(&mut self, t: Result<Vec<u16>, &'static str>, request: CopyRequest) -> Input {
        let t = match t {
            Ok(text) => text,
            Err(reason) => {
                crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
                return self.copy_failed(request.cut, reason);
            }
        };
        let CopyRequest { a, b, token, revision, cut, sequence } = request;
        match set_clipboard_if(self.hwnd, &t, sequence) {
            ClipboardWrite::Failed => return self.copy_failed(cut, "無法寫入剪貼簿，沒有複製或剪下"),
            ClipboardWrite::Changed => return self.copy_failed(cut, "剪貼簿已變更或無法核對，沒有複製或剪下"),
            ClipboardWrite::Done => {}
        }
        if !cut {
            if matches!(self.buf.message.as_str(), COPYING | CUTTING) {
                self.buf.message.clear();
            }
            return Input::Normal;
        }
        let same = (self.buf.doc.revision(), self.buf.token) == (revision, token)
            && self.view.selection() == (a, b)
            && self.buf.state == State::Ready
            && !self.buf.read_only
            && !self.buf.locked
            && self.buf.fixed.is_none()
            && !self.buf.changing_attribute()
            && self.view.comp.is_none()
            // A worker still owns its place before dependent edits. A move
            // or click instead keeps the old coordinates and makes this a copy.
            && (b - a < COPY_ASYNC || self.view.queue.front().is_none_or(Cmd::changes_text));
        if !same {
            return self.copy_failed(true, "已複製，但文件、選取範圍或編輯狀態已變更，未剪下");
        } else if self.apply_edit(a, b, b"", EditKind::Single) != Some(true) {
            crate::diagnostics::failure(crate::diagnostics::Stage::Clipboard, None);
            return self.copy_failed(true, "已複製，但無法安全刪除選取範圍，已保留原文，未剪下");
        }
        let key = (self.tab, self.buf.token);
        if self.view.queue.iter().any(Cmd::changes_text) && !self.after_cut.contains(&key) {
            self.after_cut.push(key);
        }
        Input::Normal
    }
    fn left(&mut self, p: u64) -> Option<u64> {
        let r = self.row(self.snap().row_start(p, UI)?)?;
        if p > r.from {
            let previous = r.unit(p).saturating_sub(1);
            return Some(r.offset(r.text.line.cluster(previous).0.min(previous)));
        }
        let Some(prev) = self.snap().prev_row(r.start, UI)? else { return Some(p) };
        Some(self.row(prev)?.end())
    }
    fn right(&mut self, p: u64) -> Option<u64> {
        let r = self.row(self.snap().row_start(p, UI)?)?;
        if p < r.to {
            let at = r.unit(p);
            let (s, n) = r.text.line.cluster(at);
            let next = crate::text::after_cluster(&r.text.dec.offsets, at, s.saturating_add(n));
            return Some(r.offset(next));
        }
        Some(r.next.unwrap_or(p))
    }

    fn travel(&mut self, m: Move, extend: bool) -> Option<()> {
        let (a, b) = self.view.selection();
        let to = match m {
            Move::Left if a != b && !extend => a,
            Move::Right if a != b && !extend => b,
            Move::Left => self.left(self.view.caret)?,
            Move::Right => self.right(self.view.caret)?,
            Move::WordLeft | Move::WordRight => {
                let r = self.row(self.snap().row_start(self.view.caret, UI)?)?;
                let (t, u) = (&r.text.dec.text, r.unit(self.view.caret));
                if m == Move::WordLeft && u == 0 {
                    self.left(self.view.caret)?
                } else if m == Move::WordLeft {
                    let start = text::word(t, u - 1).start;
                    r.offset(if start > 0 && class(t[start]) == 0 { text::word(t, start - 1).start } else { start })
                } else if u >= t.len() {
                    self.right(self.view.caret)?
                } else {
                    let end = text::word(t, u).end;
                    r.offset(if end < t.len() && class(t[end]) == 0 { text::word(t, end).end } else { end })
                }
            }
            Move::Home => {
                let r = self.row(self.snap().row_start(self.view.caret, UI)?)?;
                let indent = r.text.dec.text.iter().position(|&c| class(c) != 0).unwrap_or(0);
                let first = r.offset(indent);
                if self.view.caret == first { r.from } else { first }
            }
            Move::End => self.row(self.snap().row_start(self.view.caret, UI)?)?.end(),
            Move::DocHome => self.buf.start,
            Move::DocEnd => self.snap().len(),
            Move::Up | Move::Down | Move::PageUp | Move::PageDown => {
                let up = matches!(m, Move::Up | Move::PageUp);
                let page = matches!(m, Move::PageUp | Move::PageDown);
                if page {
                    self.align_top()?;
                }
                let n = if page { self.visible().saturating_sub(1).max(1) } else { 1 };
                let mut row = self.snap().row_start(self.view.caret, UI)?;
                let r = self.row(row)?;
                let x = self.view.goal_x.unwrap_or_else(|| r.x(self.view.caret));
                let mut top = self.view.top;
                for _ in 0..n {
                    let step = |at| if up { self.snap().prev_row(at, UI) } else { self.snap().next_row(at, UI) };
                    match step(row)? {
                        Some(t) => row = t,
                        None => break,
                    }
                    if page {
                        top = step(top)?.unwrap_or(top);
                    }
                }
                let to = self.row(row)?.at_x(x);
                self.view.top = top;
                self.go(to, extend);
                self.view.goal_x = Some(x);
                return Some(());
            }
        };
        self.go(to, extend);
        Some(())
    }
}
