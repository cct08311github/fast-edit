//! Searching the text of the current tab.
use crate::app::{deliver, App};
use crate::background;
use crate::edit::Cmd;
use crate::files;
use crate::tab::{Tab, Version};
use crate::text::commas;
use fastedit_core::search::Query;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Instant;

const PENDING: &str = "仍有待處理的操作，請稍後再搜尋";

// Capture the error on the worker. A newer edit may invalidate the UI
// delivery while the read is already in flight.
#[track_caller]
fn observed(hit: std::io::Result<Option<u64>>) -> std::io::Result<Option<u64>> {
    if let Err(e) = &hit {
        crate::diagnostics::failure(crate::diagnostics::Stage::Search, e.raw_os_error());
    }
    hit
}

fn wrapped(
    from: u64, wrap: u64, cancel: &std::sync::atomic::AtomicBool,
    mut search: impl FnMut(u64) -> std::io::Result<Option<u64>>,
) -> std::io::Result<Option<u64>> {
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    match search(from)? {
        None if from != wrap && !cancel.load(Ordering::Relaxed) => search(wrap),
        hit => Ok(hit),
    }
}

impl App {
    pub fn find(&mut self, text: String, back: bool) {
        let match_case = self.match_case;
        let Tab { id: tab, buf, view, .. } = self.tab_mut();
        view.invalidate_find();
        view.find_cancel = Default::default();
        if text.is_empty() {
            return;
        }
        if buf.parked.is_some() {
            view.find_note = "內容尚未載入，暫時無法搜尋".into();
            return;
        }
        if !view.queue.is_empty() || view.comp.is_some() {
            view.find_note = PENDING.into();
            return;
        }
        let enc = buf.doc.snapshot().enc;
        let q = match Query::new(&text, enc, match_case) {
            Ok(q) => Arc::new(q),
            Err(c) => {
                view.find_note = format!("{} 沒有「{c}」這個字", enc.name());
                return;
            }
        };
        view.find_note = "搜尋中…".into();
        let (a, b) = view.selection();
        let (snap, cancel, tab) = (buf.doc.snapshot().clone(), view.find_cancel.clone(), *tab);
        let of = Version::Revision(buf.token, buf.doc.revision());
        let started = background::spawn(move || {
            let hit = observed(if back {
                wrapped(a, snap.len(), &cancel, |at| q.prev(&snap, at, &cancel))
            } else {
                wrapped(b, 0, &cancel, |at| q.next(&snap, at, &cancel))
            });
            let n = q.len();
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let matched = matches!(hit, Ok(Some(_)));
            let c = cancel.clone();
            deliver(tab, of, move |a, i| {
                if c.load(Ordering::Relaxed) {
                    return;
                }
                a.found(i, hit, n);
            });
            if !matched {
                return;
            }
            let t = Instant::now();
            let total = observed(q.count(&snap, files::threads(), &cancel));
            if cancel.load(Ordering::Relaxed) { return }
            let secs = t.elapsed().as_secs_f32();
            deliver(tab, of, move |a, i| {
                if cancel.load(Ordering::Relaxed) { return }
                a.counted(i, total, secs);
            });
        });
        if let Err(e) = started {
            crate::diagnostics::failure(crate::diagnostics::Stage::Search, e.raw_os_error());
            view.find_note = "系統資源不足，無法開始搜尋".into();
        }
    }

    fn found(&mut self, i: usize, hit: std::io::Result<Option<u64>>, n: u64) {
        let mut p = self.pane(i);
        // A match must apply immediately. Queuing a selection behind an
        // edit would let it outlive both its revision and its cancel flag.
        if matches!(hit, Ok(Some(_))) && (!p.view.queue.is_empty() || p.view.comp.is_some()) {
            p.view.invalidate_find();
            p.view.find_note = PENDING.into();
            return;
        }
        match hit {
            Ok(Some(at)) => {
                let result = p.submit(Cmd::Select(at, at + n));
                self.match_selected(i, result);
            }
            Err(_) => p.view.find_note = "讀取失敗".into(),
            Ok(None) => p.view.find_note = "找不到".into(),
        }
    }

    fn match_selected(&mut self, i: usize, result: crate::edit::Input) {
        match result {
            crate::edit::Input::Normal => self.tabs[i].view.find_note = "計算筆數…".into(),
            crate::edit::Input::Rescue => {
                self.tabs[i].view.invalidate_find();
                self.rescue_typing(i);
            }
        }
    }

    fn counted(&mut self, i: usize, total: std::io::Result<Option<u64>>, secs: f32) {
        self.tabs[i].view.find_note = match total {
            Ok(Some(n)) => format!("共 {} 筆（{secs:.2} 秒）", commas(n)),
            Err(_) => "讀取失敗，無法計算筆數".into(),
            Ok(None) => return,
        };
    }
}

#[test]
fn only_an_uncancelled_miss_wraps_the_search() {
    use std::sync::atomic::AtomicBool;
    let cancel = AtomicBool::new(false);
    for (from, wrap) in [(3, 0), (3, 8)] {
        let mut calls = Vec::new();
        let result = wrapped(from, wrap, &cancel, |at| {
            calls.push(at);
            Ok((at == wrap).then_some(5))
        });
        assert_eq!(result.unwrap(), Some(5));
        assert_eq!(calls, [from, wrap]);
        assert_eq!(wrapped(from, wrap, &cancel, |at| Ok(Some(at))).unwrap(), Some(from));
        assert!(wrapped(from, wrap, &cancel, |at| {
            assert_eq!(at, from);
            Err(std::io::ErrorKind::UnexpectedEof.into())
        }).is_err());
        let stopped = wrapped(from, wrap, &cancel, |at| {
            assert_eq!(at, from);
            cancel.store(true, Ordering::Relaxed);
            Ok(None)
        });
        assert_eq!(stopped.unwrap(), None);
        assert_eq!(wrapped(from, wrap, &cancel, |_| panic!("cancelled")).unwrap(), None);
        cancel.store(false, Ordering::Relaxed);
    }
    let mut calls = 0;
    assert_eq!(wrapped(0, 0, &cancel, |_| { calls += 1; Ok(None) }).unwrap(), None);
    assert_eq!(calls, 1);
}

#[test]
fn an_unencodable_query_stops_before_starting_a_worker() {
    use fastedit_core::{Document, Enc, Snapshot, Source};
    use windows::Win32::Foundation::HWND;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let src = Source::from_bytes(b"abc".to_vec(), Enc::Big5);
    a.tab_mut().reset(Document::new(Snapshot::from_source(src.clone(), Enc::Big5)), src);
    a.push(Cmd::Select(1, 3));
    a.tab_mut().view.find_cancel = Default::default();
    let previous = a.tab().view.find_cancel.clone();
    assert!(!previous.load(Ordering::Relaxed));
    // A worker attempt would instead report a resource failure.
    crate::resources::starved(|| a.find("😀".into(), false));
    assert!(previous.load(Ordering::Relaxed));
    assert_eq!(a.tab().view.find_note, format!("{} 沒有「😀」這個字", Enc::Big5.name()));
    assert_eq!(a.tab().view.selection(), (1, 3));
    assert!(a.tab().view.queue.is_empty());
}

#[test]
fn a_selection_that_needs_rescue_cancels_the_count_and_preserves_pending_typing() {
    use windows::Win32::Foundation::HWND;

    let mut a = App::new(HWND::default(), 96.0).unwrap();
    let id = a.id();
    let cancel = a.tab().view.find_cancel.clone();
    assert!(!cancel.load(Ordering::Relaxed));
    a.tab_mut().view.find_note = "搜尋中…".into();
    a.tab_mut().view.queue.push_back(Cmd::Insert("keep".into(), fastedit_core::EditKind::Single));
    // A nonempty queue normally blocks the hit before submitting Select.
    // Exercise the defensive result handling independently of that guard.
    a.match_selected(0, crate::edit::Input::Rescue);
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(a.tabs.len(), 2);
    let original = &a.tabs[a.at(id).unwrap()];
    assert!(original.view.find_note.is_empty() && original.view.queue.is_empty());
    assert!(!original.buf.doc.dirty());
    assert_ne!(a.id(), id);
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, crate::view::UI).unwrap(), b"keep");
}

#[test]
fn a_read_error_is_not_a_miss_and_a_failed_count_keeps_the_match() {
    use windows::Win32::Foundation::HWND;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tabs[0].buf.doc.edit(0, 0, b"abcabc", 0, fastedit_core::EditKind::Single);
    a.found(0, Ok(Some(1)), 2);
    assert_eq!(a.tabs[0].view.selection(), (1, 3));
    assert_eq!(a.tabs[0].view.find_note, "計算筆數…");
    a.counted(0, Err(std::io::Error::from_raw_os_error(23)), 0.0);
    assert_eq!(a.tabs[0].view.find_note, "讀取失敗，無法計算筆數");
    assert_eq!(a.tabs[0].view.selection(), (1, 3));
    a.found(0, Ok(None), 2);
    assert_eq!(a.tabs[0].view.find_note, "找不到");
    a.found(0, Err(std::io::Error::from_raw_os_error(23)), 2);
    assert_eq!(a.tabs[0].view.find_note, "讀取失敗");
    assert_eq!(a.tabs[0].view.selection(), (1, 3));
    a.found(0, Ok(Some(4)), 2);
    a.counted(0, Ok(Some(2)), 0.5);
    a.counted(0, Ok(None), 0.0);
    assert_eq!(a.tabs[0].view.find_note, "共 2 筆（0.50 秒）");
    assert_eq!(a.tabs[0].view.selection(), (4, 6));
}

#[test]
fn a_match_with_no_queued_input_selects_immediately_even_during_a_scan_or_copy() {
    use windows::Win32::Foundation::HWND;
    use crate::tab::State;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, b"abcd", 0, fastedit_core::EditKind::Single);
    for (state, at) in [(State::Loading, 0), (State::Copying, 2)] {
        a.tab_mut().buf.state = state;
        a.found(0, Ok(Some(at)), 2);
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(a.tab().view.selection(), (at, at + 2));
    }
}

#[test]
fn pending_input_stops_before_spawning_and_a_new_request_can_search_normally() {
    use crate::window::{posted_alone, run_posted};
    use windows::Win32::Foundation::HWND;
    let _one = posted_alone();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, b"abc xyz", 0, fastedit_core::EditKind::Single);
    a.push(Cmd::Select(0, 0));
    a.find("xyz".into(), false);
    let running = a.tab().view.find_cancel.clone();
    a.tab_mut().view.queue.push_back(Cmd::Select(1, 1));
    crate::resources::starved(|| a.find("abc".into(), true));
    assert!(running.load(Ordering::Relaxed));
    assert_eq!(a.tab().view.find_note, PENDING);
    assert_eq!(a.tab().view.queue.len(), 1);
    a.pump();
    a.tab_mut().view.comp = Some((vec![0x4e2d], 1));
    crate::resources::starved(|| a.find("abc".into(), false));
    assert_eq!(a.tab().view.find_note, PENDING);
    assert_eq!(a.tab().view.selection(), (1, 1));
    assert_eq!(a.tab_mut().view.comp.take(), Some((vec![0x4e2d], 1)));
    crate::resources::starved(|| a.find("abc".into(), false));
    assert!(a.tab().view.find_note.contains("資源不足"));
    a.find("abc".into(), false);
    run_posted(&mut a, |a| a.tab().view.find_note.starts_with("共 1 筆"));
    assert_eq!(a.tab().view.selection(), (0, 3));
}

#[test]
fn a_match_cannot_select_over_pending_typing_or_composition() {
    use windows::Win32::Foundation::HWND;
    use fastedit_core::EditKind;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, b"abc", 0, EditKind::Single);
    a.tab_mut().buf.state = crate::tab::State::Copying;
    a.push(Cmd::Insert("x".into(), EditKind::Single));
    let cancel = a.tab().view.find_cancel.clone();
    assert!(!cancel.load(Ordering::Relaxed));
    a.found(0, Ok(Some(1)), 2);
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(a.tab().view.find_note, "仍有待處理的操作，請稍後再搜尋");
    assert_eq!(a.tab().view.queue.len(), 1);
    a.tab_mut().buf.state = crate::tab::State::Ready;
    a.pump();
    assert_eq!(a.tab().view.selection(), (1, 1));
    assert_eq!(a.tab().buf.doc.snapshot().read(0, 4, crate::view::UI).unwrap(), b"xabc");
    a.tab_mut().view.find_cancel = Default::default();
    a.tab_mut().view.comp = Some((vec![0x4E2D], 1));
    a.found(0, Ok(Some(2)), 2);
    assert_eq!(a.tab().view.selection(), (1, 1));
    assert_eq!(a.tab().view.comp, Some((vec![0x4E2D], 1)));
    assert!(a.tab().view.find_cancel.load(Ordering::Relaxed));
}

#[test]
fn new_navigation_cancels_an_earlier_search_without_an_edit() {
    use crate::edit::Move;
    use crate::view::Point;
    use crate::window::{posted_alone, run_posted};
    use windows::Win32::Foundation::HWND;
    let _one = posted_alone();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, b"abc xyz abc", 0, fastedit_core::EditKind::Single);
    let version = a.tab().buf.doc.revision();
    for cmd in [
        Cmd::Move(Move::DocEnd, false), Cmd::Move(Move::Left, true), Cmd::Select(1, 2),
        Cmd::SelectAll, Cmd::GotoLine(1), Cmd::Click { point: Point::tracked(3), extend: false },
        Cmd::Word(Point::tracked(6)),
    ] {
        a.find("abc".into(), false);
        let cancel = a.tab().view.find_cancel.clone();
        assert!(!cancel.load(Ordering::Relaxed));
        a.push(cmd);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(a.tab().view.find_note.is_empty());
        assert_eq!(a.tab().buf.doc.revision(), version);
    }
    a.push(Cmd::Select(0, 0));
    a.find("abc".into(), false);
    let cancel = a.tab().view.find_cancel.clone();
    a.push(Cmd::Scroll(1));
    run_posted(&mut a, |a| a.tab().view.find_note.starts_with("共 2 筆"));
    assert!(!cancel.load(Ordering::Relaxed));
    assert_eq!(a.tab().view.selection(), (0, 3));
}

#[test]
fn previous_match_starts_at_the_left_edge_and_wraps_at_the_start() {
    use crate::window::{posted_alone, run_posted};
    use windows::Win32::Foundation::HWND;
    let _one = posted_alone();
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, b"abc xyz abc abc", 0, fastedit_core::EditKind::Single);
    let version = a.tab().buf.doc.revision();
    let previous = |a: &mut App, at| {
        a.find("abc".into(), true);
        run_posted(a, |a| a.tab().view.find_note.starts_with("共 3 筆"));
        assert_eq!(a.tab().view.selection(), (at, at + 3));
        assert!(a.tab().view.queue.is_empty());
        assert_eq!(a.tab().buf.doc.revision(), version);
    };
    a.push(Cmd::Select(15, 15));
    for at in [12, 8, 0, 12] {
        previous(&mut a, at);
    }
    a.push(Cmd::Select(0, 0));
    previous(&mut a, 12);
    for (anchor, caret) in [(8, 15), (15, 8)] {
        a.push(Cmd::Select(anchor, caret));
        assert_eq!(a.tab().view.selection(), (8, 15));
        previous(&mut a, 0);
    }
}

#[test]
fn a_search_on_a_parked_tab_explains_why_it_cannot_start() {
    use windows::Win32::Foundation::HWND;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.parked = Some(crate::memory::Parked::Session(None));
    let previous = a.tab().view.find_cancel.clone();
    a.find("abc".into(), false);
    assert!(previous.load(Ordering::Relaxed));
    assert!(a.tab().view.find_note.contains("無法搜尋"));
    assert!(a.tab().buf.parked.is_some());
    a.find(String::new(), false);
    assert!(a.tab().view.find_note.is_empty());
}

#[test]
fn editing_cancels_a_pending_count_and_discards_its_late_result() {
    use windows::Win32::Foundation::HWND;
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tabs[0].buf.doc.edit(0, 0, b"abcabc", 0, fastedit_core::EditKind::Single);
    for cmd in [Cmd::Insert("x".into(), fastedit_core::EditKind::Single), Cmd::Undo, Cmd::Redo] {
        a.tabs[0].view.find_cancel = Default::default();
        let tab = a.tab();
        let (id, cancel) = (tab.id, tab.view.find_cancel.clone());
        let of = Version::Revision(tab.buf.token, tab.buf.doc.revision());
        a.found(0, Ok(Some(0)), 1);
        assert_eq!(a.tab().view.find_note, "計算筆數…");
        a.push(cmd);
        assert!(cancel.load(Ordering::Relaxed));
        assert!(a.tab().view.find_note.is_empty());
        a.receive(id, of, |app, i| app.counted(i, Ok(Some(2)), 0.0));
        assert!(a.tab().view.find_note.is_empty());
    }
}
