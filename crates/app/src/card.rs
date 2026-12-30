//! Moving to the graphics card. The first frames are drawn in software, which starts
//! much sooner; a background thread then gets a target on the card ready, and the UI
//! thread takes it over when the person pauses.
use crate::gfx::{self, rgb};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use fastedit_core::theme::LIGHT as COLOR;
use windows::core::Result;
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows_numerics::Vector2;

/// Failures, preparing or drawing, after which software drawing stays.
pub const TRIES: u32 = 3;
/// Pause after a failure.
pub const RETRY: Duration = Duration::from_secs(5);
/// A target that served this long before being lost starts the count again.
const STEADY: Duration = Duration::from_secs(60);
/// No keyboard, mouse or wheel for this long counts as a pause.
const CLOSE_WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(300);

/// Whether the targets may be exchanged now without the person noticing.
pub fn idle(quiet: Duration, composing: bool, pending: bool, dragging: bool) -> bool {
    quiet >= QUIET && !composing && !pending && !dragging
}

/// Whether an error says there is no card to use, rather than that using it failed.
#[cfg(any(test, feature = "bench"))]
pub fn no_card(error: i32) -> bool {
    use windows::Win32::Graphics::Dxgi::{DXGI_ERROR_NOT_FOUND, DXGI_ERROR_UNSUPPORTED};
    [DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_NOT_FOUND].iter().any(|e| e.0 == error)
}

/// A factory with the target and brush it made.
pub struct Set {
    pub factory: ID2D1Factory,
    pub target: gfx::Target,
}
// SAFETY: the target and its brush come from this single-threaded factory. Direct2D adds no locking to
// such a factory and what it makes, and leaves it to the program never to use them from
// two threads at once (D2D1_FACTORY_TYPE); it does not tie them to a thread. The thread
// that makes a set sends it away whole, keeps no reference and ends, so afterwards only
// the UI thread uses it.
unsafe impl Send for Set {}

/// What a preparation brought, and how long it took.
type Prepared = (Result<Set>, Duration);

struct Preparation {
    rx: Receiver<Prepared>,
    closing_at: Option<Instant>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Preparation {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

enum State {
    Off,
    /// To be prepared, not before this time.
    Waiting(Instant),
    Preparing(Preparation),
    Ready(Set),
    /// Drawing with the card since then.
    Active(Instant),
}

/// What a measurement reports.
#[cfg(feature = "bench")]
#[derive(Default)]
pub struct Log {
    /// The first preparation began, which is right after the first complete frame.
    pub started: Option<Instant>,
    pub prepared_ms: f64,
    pub error: Option<i32>,
    pub switched: Option<Instant>,
    /// The first frame drawn with the card.
    pub frame_ms: f64,
}

pub struct Card {
    state: State,
    /// The kind of target to prepare. Only tests and measurements change it.
    pub kind: D2D1_RENDER_TARGET_TYPE,
    failures: u32,
    #[cfg(feature = "bench")]
    pub log: Log,
}

impl Card {
    /// Stays with whatever draws now.
    pub fn off() -> Card {
        Card {
            state: State::Off,
            kind: D2D1_RENDER_TARGET_TYPE_HARDWARE,
            failures: 0,
            #[cfg(feature = "bench")]
            log: Log::default(),
        }
    }
    pub fn new() -> Card {
        Card { state: State::Waiting(Instant::now()), ..Card::off() }
    }

    /// Starts preparing in the background, if that is due. The UI thread must never
    /// wait for it while the window exists: making a swap chain from another thread
    /// may send the window messages (DXGI, "Multithreading and DXGI").
    pub fn start(&mut self, hwnd: HWND, size: (u32, u32), dpi: f32, font_size: f32, now: Instant) {
        if !matches!(self.state, State::Waiting(t) if now >= t) {
            return;
        }
        let (tx, rx) = channel();
        let preparing = Preparation { rx, closing_at: None, cancel: Arc::default() };
        let cancel = preparing.cancel.clone();
        let (hwnd, kind) = (hwnd.0 as isize, self.kind);
        let started = crate::background::spawn(move || {
            let from = Instant::now();
            let set = prepare(HWND(hwnd as _), kind, size, dpi, font_size, &cancel);
            let _ = tx.send((set, from.elapsed()));
            // Closing keeps the window pumping messages until preparation ends.
            // Also wake it if Windows could not arm the retry timer.
            if cancel.load(Ordering::Acquire) && Arc::strong_count(&cancel) > 1 {
                crate::window::post(|_| {});
            }
        });
        if started.is_err() {
            return self.failed();
        }
        self.state = State::Preparing(preparing);
        #[cfg(feature = "bench")]
        self.log.started.get_or_insert(now);
    }

    /// Takes in what the background thread has sent, without waiting.
    pub fn poll(&mut self) {
        let State::Preparing(p) = &self.state else { return };
        match p.rx.try_recv() {
            Err(TryRecvError::Empty) => {}
            _ if p.cancel.load(Ordering::Acquire) => {
                // If closing is called off, the window can use the card again.
                self.state = State::Waiting(Instant::now() + RETRY);
            }
            Ok((set, _took)) => {
                #[cfg(feature = "bench")]
                {
                    self.log.prepared_ms = _took.as_secs_f64() * 1e3;
                    self.log.error = set.as_ref().err().map(|e| e.code().0);
                }
                match set {
                    Ok(set) => self.state = State::Ready(set),
                    Err(_) => self.failed(),
                }
            }
            Err(TryRecvError::Disconnected) => self.failed(),
        }
    }

    pub fn ready(&self) -> bool {
        matches!(self.state, State::Ready(_))
    }
    /// Preparing, or prepared and not yet in use.
    pub fn waiting(&self) -> bool {
        matches!(self.state, State::Preparing(_) | State::Ready(_))
    }
    /// The prepared set, to be put to use with `active` or given up with `failed`.
    pub fn take(&mut self) -> Option<Set> {
        match std::mem::replace(&mut self.state, State::Off) {
            State::Ready(set) => Some(set),
            other => {
                self.state = other;
                None
            }
        }
    }
    pub fn active(&mut self) {
        self.state = State::Active(Instant::now());
        #[cfg(feature = "bench")]
        self.log.switched.get_or_insert_with(Instant::now);
    }
    /// The target in use stopped working.
    pub fn lost(&mut self) {
        self.lost_at(Instant::now());
    }
    fn lost_at(&mut self, now: Instant) {
        match &self.state {
            State::Preparing(p) => {
                // The worker may still use the HWND. Keep its receiver until poll drains it.
                p.cancel.store(true, Ordering::Release);
                return;
            }
            State::Off | State::Waiting(_) | State::Ready(_) => return,
            State::Active(since) if now.saturating_duration_since(*since) >= STEADY => self.failures = 0,
            State::Active(_) => {}
        }
        self.failed();
    }
    pub fn failed(&mut self) {
        self.failures += 1;
        self.state = if self.failures < TRIES { State::Waiting(Instant::now() + RETRY) } else { State::Off };
    }

    /// Called on the owning thread before DestroyWindow. Do not destroy the
    /// HWND while a driver call can still use it. Do not block the window either.
    pub fn ready_to_close(&mut self) -> bool {
        if let State::Preparing(p) = &self.state {
            p.cancel.store(true, Ordering::Release);
            self.poll();
        }
        !matches!(self.state, State::Preparing(_))
    }

    /// A stalled driver must not keep an automatic exit pending forever.
    /// Abandon only the close request. The worker still owns the HWND.
    pub fn close_overdue(&mut self, now: Instant) -> bool {
        let State::Preparing(p) = &mut self.state else { return false };
        let since = *p.closing_at.get_or_insert(now);
        if now.saturating_duration_since(since) < CLOSE_WAIT { return false }
        p.closing_at = None;
        true
    }

    pub fn continue_working(&mut self) {
        if let State::Preparing(p) = &mut self.state {
            p.closing_at = None;
        }
    }

    /// After detach, cover an abnormal exit from the message loop. The normal
    /// close already drained the worker. Keep dispatching synchronous sends
    /// without removing queued messages or re-entering with an App borrow.
    pub fn finish(self, limit: Duration) {
        use windows::Win32::UI::WindowsAndMessaging::{PeekMessageW, MSG, PM_NOREMOVE};
        if let State::Preparing(p) = self.state {
            p.cancel.store(true, Ordering::Release);
            let start = Instant::now();
            while start.elapsed() < limit {
                // SAFETY: a valid local buffer. Peek dispatches pending sent messages.
                let _ = unsafe { PeekMessageW(&mut MSG::default(), None, 0, 0, PM_NOREMOVE) };
                let left = limit.saturating_sub(start.elapsed());
                if !matches!(p.rx.recv_timeout(left.min(Duration::from_millis(10))), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
                    break;
                }
            }
        }
    }

    /// Before the first preparation has ended, well or badly.
    #[cfg(feature = "bench")]
    pub fn under_way(&self) -> bool {
        matches!(self.state, State::Waiting(_) if self.failures == 0) || matches!(self.state, State::Preparing(_))
    }
    /// Nothing is going to change any more.
    #[cfg(feature = "bench")]
    pub fn settled(&self) -> bool {
        matches!(self.state, State::Off | State::Active(_))
    }
}

fn may_prepare(hwnd: HWND, cancel: &AtomicBool) -> Result<()> {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    // The normal close path keeps this HWND alive. Also reject a window
    // already gone after an unexpected teardown.
    if cancel.load(Ordering::Acquire) || !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
        return Err(windows::Win32::Foundation::E_ABORT.into());
    }
    Ok(())
}

/// Runs on a thread of its own, with a factory of its own.
fn prepare(
    hwnd: HWND, kind: D2D1_RENDER_TARGET_TYPE, size: (u32, u32), dpi: f32, font_size: f32, cancel: &AtomicBool,
) -> Result<Set> {
    may_prepare(hwnd, cancel)?;
    let factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
    may_prepare(hwnd, cancel)?;
    let target = gfx::target(&factory, hwnd, kind, size)?;
    may_prepare(hwnd, cancel)?;
    unsafe { target.rt.SetDpi(dpi, dpi) };
    may_prepare(hwnd, cancel)?;
    warm_up(&target.rt, &target.brush, font_size)?;
    Ok(Set { factory, target })
}

const MIN_WIDTH: f32 = 200.0;
const LEFT: f32 = 4.0;

/// Draws off screen what a first frame draws, so that the driver's parts, its shaders
/// and the glyphs are ready. Nothing is shown in the window.
fn warm_up(t: &ID2D1HwndRenderTarget, brush: &ID2D1SolidColorBrush, font_size: f32) -> Result<()> {
    unsafe {
        let mut area = t.GetSize();
        area.width = area.width.max(MIN_WIDTH);
        area.height = area.height.max(crate::view::STATUS_H);
        let off = t.CreateCompatibleRenderTarget(Some(&area), None, None, D2D1_COMPATIBLE_RENDER_TARGET_OPTIONS_NONE)?;
        let dw: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
        let text: Vec<u16> = "0123456789 ABCDEFG abcdefg []{}=/:.,_- 交易處理完成，第行字".encode_utf16().collect();
        let body = gfx::body_format(&dw, font_size)?;
        let ui = gfx::ui_format(&dw)?;
        let rows = [dw.CreateTextLayout(&text, &body, 1.0e6, font_size * 2.0)?, dw.CreateTextLayout(&text, &ui, 1.0e6, 24.0)?];
        // Prepare the first clipped progress label before a large copy competes
        // for disk access. Keep it at the top even on a small render target.
        let progress: Vec<u16> = crate::draw::copy_status(0).encode_utf16().collect();
        let status = dw.CreateTextLayout(&progress, &ui, area.width - LEFT, crate::view::STATUS_H)?;
        off.BeginDraw();
        off.Clear(Some(&rgb(COLOR.page)));
        brush.SetColor(&rgb(COLOR.selection));
        off.FillRectangle(&D2D_RECT_F { left: 0.0, top: 0.0, right: 200.0, bottom: 20.0 }, brush);
        brush.SetColor(&rgb(COLOR.ink));
        for (i, row) in rows.iter().enumerate() {
            let at = Vector2 { X: LEFT, Y: i as f32 * font_size * 2.0 };
            off.DrawTextLayout(at, row, brush, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT);
        }
        off.DrawTextLayout(Vector2 { X: LEFT, Y: 0.0 }, &status, brush, D2D1_DRAW_TEXT_OPTIONS_CLIP);
        off.EndDraw(None, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{test_window, Gfx};
    use windows::Win32::UI::WindowsAndMessaging::{DestroyWindow, DispatchMessageW, PeekMessageW, MSG, PM_REMOVE};

    #[test]
    fn only_a_missing_card_leaves_a_measurement_out() {
        // DXGI_ERROR_UNSUPPORTED, DXGI_ERROR_NOT_FOUND.
        for code in [0x887a_0004u32, 0x887a_0002] {
            assert!(no_card(code as i32));
        }
        // Out of memory, a removed device, an unexplained failure.
        for code in [0x8007_000eu32, 0x887a_0005, 0x8000_4005] {
            assert!(!no_card(code as i32));
        }
    }

    /// Waits as the program does: handling the window's messages all the while.
    fn settle(card: &mut Card) {
        let from = Instant::now();
        while matches!(card.state, State::Preparing(_)) {
            let mut m = MSG::default();
            while unsafe { PeekMessageW(&mut m, None, 0, 0, PM_REMOVE) }.as_bool() {
                unsafe { DispatchMessageW(&m) };
            }
            std::thread::sleep(Duration::from_millis(5));
            card.poll();
            assert!(from.elapsed() < Duration::from_secs(60), "preparation did not end");
        }
    }
    fn draw(g: &mut Gfx, size: (u32, u32)) {
        assert!(g.frame(size, 96.0, |c| c.clear(rgb(0xFFFFFF))));
    }

    #[test]
    fn a_tiny_target_still_prepares_the_copy_label() {
        let hwnd = test_window(32, 16);
        let set = prepare(hwnd, D2D1_RENDER_TARGET_TYPE_SOFTWARE, (32, 16), 144.0, 15.0, &AtomicBool::new(false)).unwrap();
        let pixels = unsafe { set.target.rt.GetPixelSize() };
        assert_eq!((pixels.width, pixels.height), (32, 16));
        drop(set);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn progress_fits_the_warmed_area_in_the_status_font() {
        let dw: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.unwrap();
        let ui = gfx::ui_format(&dw).unwrap();
        for percent in [0, 3, 99, 100] {
            let label = crate::draw::copy_status(percent);
            assert_eq!(label, format!("正在建立本機副本 {percent}%"));
            let text: Vec<u16> = label.encode_utf16().collect();
            let layout = unsafe { dw.CreateTextLayout(&text, &ui, MIN_WIDTH - LEFT, crate::view::STATUS_H) }.unwrap();
            let mut m = DWRITE_TEXT_METRICS::default();
            unsafe { layout.GetMetrics(&mut m) }.unwrap();
            assert_eq!(m.lineCount, 1);
            assert!(m.width > 0.0 && m.width <= MIN_WIDTH - LEFT);
            assert!(m.height > 0.0 && m.height <= crate::view::STATUS_H);
        }
    }

    #[test]
    fn closing_cancels_a_slow_preparation_without_blocking_the_message_loop() {
        let hwnd = test_window(32, 16);
        let mut card = Card::new();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        card.state = State::Preparing(Preparation { rx, closing_at: None, cancel: cancel.clone() });
        // Withhold completion until close returns. If close blocks, release
        // the channel after a timeout so that the regression fails promptly.
        let (release, wait) = channel();
        let worker = std::thread::spawn(move || {
            if wait.recv_timeout(Duration::from_secs(5)).is_ok() {
                let _ = tx.send((Err(windows::Win32::Foundation::E_ABORT.into()), Duration::ZERO));
            }
        });
        assert!(!card.ready_to_close());
        assert!(cancel.load(Ordering::Acquire));
        assert!(may_prepare(hwnd, &cancel).is_err());
        release.send(()).unwrap();
        worker.join().unwrap();
        assert!(card.ready_to_close());
        assert_eq!(card.failures, 0);
        unsafe { DestroyWindow(hwnd) }.unwrap();
        assert!(may_prepare(hwnd, &AtomicBool::new(false)).is_err());
    }

    #[test]
    fn a_hung_driver_cancels_only_the_close_request_until_the_worker_releases_the_window() {
        let mut card = Card::new();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        card.state = State::Preparing(Preparation { rx, closing_at: None, cancel: cancel.clone() });
        let start = Instant::now();
        assert!(!card.ready_to_close());
        assert!(cancel.load(Ordering::Acquire));
        assert!(!card.close_overdue(start));
        card.continue_working();
        assert!(!card.close_overdue(start + CLOSE_WAIT));
        assert!(card.close_overdue(start + CLOSE_WAIT * 2));
        assert!(!card.ready_to_close());
        assert!(!card.close_overdue(start + CLOSE_WAIT * 2));
        assert!(tx.send((Err(windows::Win32::Foundation::E_ABORT.into()), Duration::ZERO)).is_ok());
        assert!(card.ready_to_close());
        assert!(!card.close_overdue(start + CLOSE_WAIT * 3));
    }

    #[test]
    fn loss_during_preparation_preserves_the_worker_until_it_finishes() {
        let mut card = Card::new();
        let (tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        card.state = State::Preparing(Preparation { rx, closing_at: None, cancel: cancel.clone() });
        card.lost();
        assert!(cancel.load(Ordering::Acquire));
        assert!(!card.ready_to_close());
        assert!(tx.send((Err(windows::Win32::Foundation::E_ABORT.into()), Duration::ZERO)).is_ok());
        assert!(card.ready_to_close());
        assert!(matches!(card.state, State::Waiting(_)));
        card.lost();
        assert_eq!(card.failures, 0);
    }

    #[test]
    fn disconnected_workers_and_dropped_receivers_do_not_leave_a_preparation_running() {
        let mut card = Card::new();
        let (tx, rx) = channel();
        card.state = State::Preparing(Preparation { rx, closing_at: None, cancel: Arc::default() });
        drop(tx);
        card.poll();
        assert_eq!(card.failures, 1);
        assert!(matches!(card.state, State::Waiting(_)));
        let (_tx, rx) = channel();
        let cancel = Arc::new(AtomicBool::new(false));
        card.state = State::Preparing(Preparation { rx, closing_at: None, cancel: cancel.clone() });
        card.finish(Duration::ZERO);
        assert!(cancel.load(Ordering::Acquire));
    }

    #[test]
    fn losing_a_steady_card_resets_failures_and_off_ignores_loss() {
        let mut card = Card::off();
        card.lost();
        assert_eq!(card.failures, 0);
        card.failures = TRIES - 1;
        card.active();
        card.lost();
        assert_eq!(card.failures, TRIES);
        assert!(matches!(card.state, State::Off));
        let active = Instant::now();
        card.state = State::Active(active);
        card.lost_at(active + STEADY);
        assert_eq!(card.failures, 1);
        assert!(matches!(card.state, State::Waiting(_)));
    }

    #[test]
    fn pauses() {
        let long = QUIET;
        assert!(idle(long, false, false, false));
        assert!(!idle(QUIET - Duration::from_millis(1), false, false, false));
        assert!(!idle(long, true, false, false));
        assert!(!idle(long, false, true, false));
        assert!(!idle(long, false, false, true));
    }

    #[test]
    fn prepared_in_the_background_then_used_here() {
        let hwnd = test_window(200, 100);
        // Without a graphics card, whatever Direct2D picks stands in for one.
        let mut moved = false;
        for kind in [D2D1_RENDER_TARGET_TYPE_HARDWARE, D2D1_RENDER_TARGET_TYPE_DEFAULT] {
            let mut g = Gfx::new(hwnd, 15.0).unwrap();
            draw(&mut g, (200, 100));
            g.card.kind = kind;
            g.prepare_card((200, 100), 96.0, Instant::now());
            // Zooming meanwhile does not disturb it.
            g.set_font_size(18.0).unwrap();
            settle(&mut g.card);
            if !g.card.ready() {
                continue;
            }
            let preserves = matches!(&g.card.state, State::Ready(s) if s.target.preserves_pixels());
            assert!(g.switch((300, 150)));
            assert!(g.on_card);
            assert_eq!(g.pixel_size(), Some((300, 150)));
            for retained in [false, preserves] {
                assert!(g.frame((300, 150), 96.0, |c| {
                    assert_eq!(c.retained, retained);
                    c.clear(rgb(0xFFFFFF));
                }));
            }
            assert!(g.on_card);
            moved = true;
            break;
        }
        assert!(moved);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }

    #[test]
    fn a_failing_card_is_tried_only_so_often() {
        let hwnd = test_window(200, 100);
        let mut g = Gfx::new(hwnd, 15.0).unwrap();
        let mut tries = 0;
        for i in 1..=TRIES + 2 {
            // No window: making the target fails.
            g.card.start(HWND::default(), (200, 100), 96.0, 15.0, Instant::now() + RETRY * 2 * i);
            tries += g.card.waiting() as u32;
            settle(&mut g.card);
            assert!(!g.switch((200, 100)));
            draw(&mut g, (200, 100));
            assert!(!g.on_card);
        }
        assert_eq!(tries, TRIES);
        unsafe { DestroyWindow(hwnd) }.unwrap();
    }
}
