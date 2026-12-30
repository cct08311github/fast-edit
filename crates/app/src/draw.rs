//! Putting a frame together: the text, the find bar and the status line.
use crate::app::App;
use crate::gfx::{self, rgb};
use crate::tab::State;
use crate::text::{commas, composed, size};
use crate::view::{Pane, Row, RowChanges, FIND_H, PAD, STATUS_H, UI};
use fastedit_core::theme::LIGHT as COLOR;
use crate::window::trace::mark;
use std::sync::atomic::Ordering;
#[cfg(feature = "bench")]
use std::time::Instant;
use windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_RANGE;

const ROW_FAILED: &str = "這一列無法顯示";
const PAGE: u64 = fastedit_core::source::PAGE as u64;

pub(crate) struct Painted {
    body: Body,
    strip: crate::tabs::Frame,
    status: Option<(String, String)>,
}

/// The text identities are checked by View::visible_rows without
/// retaining an extra copy of any row. Everything else inside the
/// document rectangle, including line numbers, must also match.
#[derive(PartialEq)]
struct Body {
    page: Page,
    revision: u64,
    caret: Option<(f32, f32)>,
}

#[derive(PartialEq)]
struct Page {
    tab: u64,
    document: u64,
    scroll: u64,
    size: (u32, u32),
    dpi: f32,
    gutter: f32,
    tx: f32,
    top: f32,
    height: f32,
    line_height: f32,
    continued: bool,
    numbers: Vec<Option<u64>>,
}

struct Line {
    y: f32,
    number: Option<u64>,
    row: Row,
}

struct Band {
    top: f32,
    bottom: f32,
    first: usize,
    end: usize,
}

/// One edit in a stationary plain view. When the same long line fills
/// the page, several distant cuts may move independently.
fn repaint_bands(old: &Body, new: &Body, changes: &RowChanges, lines: &[Line], width: f32) -> Option<Vec<Band>> {
    let RowChanges::Edited(rows) = changes else { return None };
    let page = &new.page;
    if old.page != *page || old.revision.checked_add(1) != Some(new.revision)
        || (!page.continued && rows.len() != 1)
    {
        return None;
    }
    for (_, y) in [old.caret, new.caret].into_iter().flatten() {
        if !rows.iter().any(|(i, _)| lines.get(*i).is_some_and(|l| l.y == y)) {
            return None;
        }
    }
    let scale = page.dpi / 96.0;
    let lh = page.line_height;
    let bounded = |line: &gfx::Line| if page.continued {
        line.stays_near_segmented_row(page.tx, (page.gutter, width))
    } else {
        line.stays_near_row()
    };
    if scale < 1.0 || lh < 8.0 || !lines.iter().all(|l| bounded(&l.row.text.line)) {
        return None;
    }
    let mut bands: Vec<Band> = Vec::new();
    for &(i, ref prior) in rows {
        let y = lines.get(i)?.y;
        if !bounded(&prior.upgrade()?.line) {
            return None;
        }
        let top = ((y - lh) * scale).floor() / scale;
        let bottom = ((y + 2.0 * lh) * scale).ceil() / scale;
        // Draw beyond the pixel-aligned clip to restore neighbouring
        // ink in the original order. Merge overlapping spans as we go.
        let band = Band {
            top: top.max(page.top),
            bottom: bottom.min(page.top + page.height),
            first: i.saturating_sub(3),
            end: (i + 4).min(lines.len()),
        };
        if let Some(last) = bands.last_mut().filter(|b| b.end >= band.first) {
            last.bottom = band.bottom;
            last.end = band.end;
        } else {
            bands.push(band);
        }
    }
    Some(bands)
}

#[test]
fn moving_cuts_merge_neighbouring_rows_but_leave_distant_bands_separate() {
    use fastedit_core::{rows::CUT, Document, Enc, Snapshot, Source};
    use windows::Win32::Foundation::HWND;

    let mut app = App::new(HWND::default(), 96.0).unwrap();
    let mut bytes = vec![b'W'; 18 * CUT as usize];
    bytes[17 * CUT as usize..].fill(b'x');
    let source = Source::from_bytes(bytes, Enc::Utf8);
    app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
    let mut p = app.here();
    let replacement = p.row(17 * CUT).unwrap();
    let mut lines: Vec<_> = (0..17).map(|i| {
        let row = p.row(i * CUT).unwrap();
        assert_eq!(row.next, Some(row.to));
        Line { y: 40.0 + 20.0 * i as f32, number: None, row }
    }).collect();
    let mut paint = |lines: &mut [Line]| p.view.visible_rows(96.0, lines.iter_mut().map(|l| (&mut l.row, l.y)));
    assert!(matches!(paint(&mut lines), RowChanges::Resized));
    for i in [0, 1, 8, 16] {
        lines[i].row.text = replacement.text.clone();
    }
    let changes = paint(&mut lines);
    let body = |revision| Body {
        page: Page {
            tab: 1, document: 1, scroll: 0, size: (300, 400), dpi: 96.0, gutter: 24.0,
            tx: 28.0, top: 40.0, height: 340.0, line_height: 20.0, continued: true, numbers: vec![],
        },
        revision, caret: None,
    };
    let (mut old, mut new) = (body(1), body(2));
    let bands = repaint_bands(&old, &new, &changes, &lines, 300.0).unwrap();
    let extents: Vec<_> = bands.iter().map(|b| (b.first, b.end, b.top, b.bottom)).collect();
    assert_eq!(extents, [(0, 12, 40.0, 240.0), (13, 17, 340.0, 380.0)]);
    new.page.scroll = 1;
    assert!(repaint_bands(&old, &new, &changes, &lines, 300.0).is_none());
    new.page.scroll = 0;
    old.page.continued = false;
    new.page.continued = false;
    assert!(repaint_bands(&old, &new, &changes, &lines, 300.0).is_none());
}

#[test]
fn a_missing_edited_row_requires_a_full_paint() {
    let changes = RowChanges::Edited(vec![(1, std::rc::Weak::new())]);
    for caret in [None, Some((32.0, 40.0))] {
        let body = |revision| Body {
            page: Page {
                tab: 1, document: 1, scroll: 0, size: (300, 200), dpi: 96.0, gutter: 24.0,
                tx: 28.0, top: 40.0, height: 120.0, line_height: 20.0, continued: false, numbers: vec![],
            },
            revision,
            caret,
        };
        assert!(repaint_bands(&body(1), &body(2), &changes, &[], 300.0).is_none());
    }
}

pub(crate) fn copy_status(percent: u64) -> String {
    format!("正在建立本機副本 {percent}%")
}

impl App {
    #[cfg(test)]
    pub fn paint(&mut self) -> Option<(i32, i32, i32)> {
        self.paint_window(false)
    }

    /// Returns the caret rectangle in pixels, for the input method window.
    /// Only an internal refresh with no invalidated pixels can be redundant.
    pub(crate) fn paint_window(&mut self, internal: bool) -> Option<(i32, i32, i32)> {
        mark(if internal { "背景更新" } else { "開始" });
        #[cfg(feature = "bench")]
        {
            self.stats.paints += 1;
        }
        self.pump();
        mark("指令");
        // Before the view, whose place depends on how many rows the tabs take.
        self.lay_strip();
        let top = self.strip.height();
        let (focused, blink, find_open, match_case) = (self.focused, self.blink, self.find_open, self.match_case);
        let kept = self.kept.clone();
        let closing = self.closing_after_save();
        let (notice, kept) = (self.journal.notice(), kept.as_deref());
        let mut p = self.here();
        p.view.frame += 1;
        let loaded = p.buf.parked.is_none();
        let mut complete = loaded && p.view.queue.is_empty();
        if loaded && p.view.reveal && p.show_caret().is_none() {
            complete = false;
        }
        let (w, h) = (p.dip(p.size.0), p.dip(p.size.1));
        let (y0, body, lh) = (p.head, p.body(), p.gfx.line_height);
        let lines = p.snap().newlines().unwrap_or(p.snap().len() / 40);
        let digits = (lines + 1).max(999).to_string().len();
        p.view.gutter = digits as f32 * p.gfx.char_width + 2.0 * PAD;

        let mut out: Vec<Line> = vec![];
        let (mut at, mut y) = (loaded.then_some(p.view.top), y0);
        // A parked tab has no pages. App::resumed clears wanted and
        // surfaces the error in the status bar if verification fails.
        let mut waiting = (!loaded && p.buf.wanted().is_some()).then_some(y0);
        let mut unreadable = false;
        let mut number_pending = false;
        while y < y0 + body {
            let Some(start) = at else { break };
            let (row, failed) = fastedit_core::source::cached_read(|| p.row(start));
            let Some(row) = row else {
                unreadable |= failed;
                waiting = Some(y);
                complete = false;
                break;
            };
            let (number, failed) = fastedit_core::source::cached_read(|| line_number(p.snap(), start));
            let number = number.unwrap_or_else(|| {
                unreadable |= failed;
                number_pending = true;
                complete = false;
                None
            });
            at = row.next;
            out.push(Line { y, number, row });
            y += lh;
        }
        let changes = p.view.visible_rows(p.dpi, out.iter_mut().map(|l| (&mut l.row, l.y)));
        let len = p.snap().len();
        let bottom = at.unwrap_or(len);
        p.view.scroll = (p.view.top, bottom.saturating_sub(p.view.top).max(1), len.max(1));

        let (a, b) = p.view.selection();
        let tx = p.view.text_origin();
        let mut caret = None;
        // Text being composed is drawn in place, inside a copy of its row.
        let mut composing = None;
        if let Some((comp, cur)) = &p.view.comp {
            if let Some(l) = out.iter().find(|l| l.row.start <= a && a <= l.row.to && l.row.next.is_none_or(|n| a < n)) {
                let u = l.row.unit(a);
                let t = composed(&l.row.text.dec.text, u, comp);
                if let Ok(layout) = p.gfx.layout(&t) {
                    let r = DWRITE_TEXT_RANGE { startPosition: u as u32, length: comp.len() as u32 };
                    let _ = unsafe { layout.SetUnderline(true, r) };
                    caret = Some((tx + gfx::x_of(&layout, u + cur), l.y));
                    composing = Some((l.row.start, layout));
                }
            }
        }
        if caret.is_none() {
            caret = out
                .iter()
                .find(|l| l.row.start <= p.view.caret && l.row.next.map_or(p.view.caret <= len, |n| p.view.caret < n))
                .map(|l| (tx + l.row.x(p.view.caret), l.y));
        }
        let (left, mut right, urgent) = p.status(notice, kept, closing);
        let status_width = status_width(w, urgent, &mut right);
        if report_read(&mut p.view.read_warning, p.buf.source.id(), waiting.is_some() || number_pending, unreadable) {
            crate::diagnostics::failure(crate::diagnostics::Stage::Read, None);
        }
        let wait_text = if unreadable { "目前讀不到這一段，連線恢復後會自動顯示" } else { "載入中…" };
        let show_caret = focused && blink;
        let find = find_open.map(|goto| {
            if goto {
                "輸入行號後按 Enter".to_string()
            } else {
                let case = if match_case { "區分大小寫" } else { "不分大小寫" };
                format!("{}　Enter 下一筆，Shift+Enter 上一筆，Alt+C {case}", p.view.find_note)
            }
        });
        let (gutter, dpi) = (p.view.gutter, p.dpi);
        let ink = rgb(COLOR.ink);
        // Only reuse an opaque rectangle bounded by whole pixels. A
        // partial edge could be blended twice by the status or tab bar.
        let plain = complete && a == b && p.view.comp.is_none() && find.is_none()
            && body > 0.0 && w > gutter
            && (y0 * dpi / 96.0).fract() == 0.0 && (STATUS_H * dpi / 96.0).fract() == 0.0;
        let page = plain.then(|| Body {
            page: Page {
                tab: p.tab, document: p.buf.token, scroll: p.view.top, size: p.size,
                dpi, gutter, tx, top: y0, height: body, line_height: lh,
                continued: !out.is_empty() && out.iter().all(|l| l.row.next == Some(l.row.to)),
                numbers: out.iter().map(|l| l.number).collect(),
            },
            revision: p.buf.doc.revision(),
            caret: caret.filter(|_| show_caret),
        }).filter(|_| self.strip.tip_for.is_none());
        let previous = self.painted.as_ref().map(|p| &p.body);
        let same = matches!(changes, RowChanges::Same) && page.is_some() && page.as_ref() == previous;
        let bands = previous.zip(page.as_ref())
            .and_then(|(old, new)| repaint_bands(old, new, &changes, &out, w));
        let strip = &self.strip;
        let tabs = strip.frame(&self.tabs, self.active, focused);
        // Both reuse paths require a positive body between tabs and
        // status, whole pixel edges and no overlays. Bands start at
        // or below page.top. A full repaint always clears the strip.
        let keep_strip = (same || bands.is_some()) && self.painted.as_ref().is_some_and(|p| p.strip == tabs);
        #[cfg(any(test, feature = "bench"))]
        let retained = std::cell::Cell::new(false);
        mark("排版");
        let px = |v: f32| (v * dpi / 96.0) as i32;
        // The input method's window stays where it can be seen.
        let caret_rect = caret.map(|(x, y)| (px(x.clamp(gutter, w.max(gutter))), px(y), px(lh)));
        // Still run the commands, layout, caret and scrollbar updates. Only
        // avoid presenting the identical frame after background callbacks.
        // "same" requires a complete, unobscured page on both paints.
        // A timing sample always needs a new successful EndDraw.
        #[cfg(feature = "bench")]
        let internal = internal && !self.stats.awaiting_frame();
        let status = self.painted.as_ref().and_then(|p| p.status.as_ref());
        let same_left = status.is_some_and(|(l, _)| l == &left);
        let same_right = status.is_some_and(|(_, r)| r == &right);
        let layout_failed = || out.iter().any(|l| l.row.text.line.layout_failed());
        if internal && same && keep_strip && same_left && same_right
            && self.frame_complete && self.gfx.has_frame(dpi) && !layout_failed()
        {
            #[cfg(any(test, feature = "bench"))]
            {
                self.unchanged_refreshes += 1;
            }
            mark("畫面相同");
            self.after_paint(bottom, len);
            return caret_rect;
        }
        let ok = self.gfx.frame(self.size, dpi, |c| {
            #[cfg(any(test, feature = "bench"))]
            retained.set(c.retained);
            let numbers = |rows: &[Line]| rows.iter().filter(|l| l.number.is_some()).count();
            let paint = |rows: &[Line]| {
                c.rect(0.0, y0, gutter, body, rgb(COLOR.gutter));
                for l in rows {
                    if let Some(n) = l.number {
                        c.text(&n.to_string(), PAD, l.y, gutter - PAD, lh, rgb(COLOR.faint));
                    }
                }
                mark("背景與行號");
                c.clip(gutter, y0, w - gutter, body, || {
                    for l in rows {
                        let r = &l.row;
                        if a < b && a <= r.to && b > r.start && composing.is_none() {
                            let eol = if r.next.is_some_and(|n| b >= n && n > r.to) { lh * 0.35 } else { 0.0 };
                            r.text.line.selection(r.unit(a), r.unit(b), eol, |x, width| {
                                c.rect(tx + x, l.y, width, lh, rgb(COLOR.selection));
                            });
                        }
                        match &composing {
                            Some((s, layout)) if *s == r.start => c.layout(tx, l.y, layout, ink),
                            _ => c.line(tx, l.y, &r.text.line, ink, (gutter, w)),
                        }
                        // Not a matter of waiting: the rows below are still shown.
                        if r.text.line.layout_failed() {
                            c.rect(gutter, l.y, w - gutter, lh, rgb(COLOR.page));
                            c.text(ROW_FAILED, gutter + PAD, l.y, w, lh, rgb(COLOR.faint));
                        }
                    }
                    if let Some(y) = waiting {
                        c.text(wait_text, gutter + PAD, y, w, lh, rgb(COLOR.faint));
                    }
                    // Scrolled off to the left, it is not drawn anywhere else.
                    if let (Some((x, y)), true) = (caret.filter(|c| c.0 >= gutter), show_caret) {
                        c.rect(x, y, 1.5, lh, ink);
                    }
                });
                mark("正文");
            };
            if same && c.retained {
                c.keep_numbers(numbers(&out));
                mark("沿用正文");
            } else if let Some(bands) = bands.as_ref().filter(|_| c.retained) {
                for b in bands {
                    c.clip(0.0, b.top, w, b.bottom - b.top, || {
                        c.rect(0.0, 0.0, w, h, rgb(COLOR.page));
                        c.keep_numbers(numbers(&out[..b.first]));
                        paint(&out[b.first..b.end]);
                    });
                }
                c.keep_numbers(numbers(&out));
            } else {
                c.clear(rgb(COLOR.page));
                paint(&out);
            }
            if let Some(t) = &find {
                c.rect(0.0, top, w, FIND_H, rgb(COLOR.bar));
                c.text(t, 330.0, top, w - 330.0, FIND_H, ink);
            }
            c.rect(0.0, h - STATUS_H, w, STATUS_H, rgb(COLOR.bar));
            c.text(&left, PAD, h - STATUS_H, status_width, STATUS_H, ink);
            mark(if same_left { "狀態列左同" } else { "狀態列左" });
            c.text(&right, (w - 370.0).max(PAD), h - STATUS_H, 370.0, STATUS_H, ink);
            mark(if same_right { "狀態列右同" } else { "狀態列右" });
            if !keep_strip || !c.retained {
                strip.draw(c, &tabs);
            }
            strip.draw_tip(c);
            mark(if keep_strip && c.retained { "沿用頁籤" } else { "頁籤" });
        });
        #[cfg(feature = "bench")]
        let now = Instant::now();
        mark("顯示");
        if layout_failed() {
            // A failed piece is cached in its Line. Do not credit this
            // frame or keep returning the same failure on later paints.
            complete = false;
            self.tab_mut().view.forget_failed_texts();
        }
        self.draw_failures = if ok { 0 } else { self.draw_failures.saturating_add(1) };
        self.frame_complete = complete && ok;
        self.painted = page.filter(|_| self.frame_complete).map(|body| {
            let status = (left.len() <= gfx::LABEL_BYTES && right.len() <= gfx::LABEL_BYTES).then_some((left, right));
            Painted { body, strip: tabs, status }
        });
        #[cfg(any(test, feature = "bench"))]
        if self.frame_complete && retained.get() {
            self.body_reuses += u64::from(same);
            self.strip_reuses += u64::from(keep_strip);
            self.row_repaints += u64::from(bands.is_some());
        }
        if self.frame_complete {
            #[cfg(feature = "bench")]
            if crate::boot::frame(self.tab().buf.path.is_some(), self.tab().view.pending()) {
                self.quit = true;
            }
            #[cfg(feature = "bench")]
            crate::bench::frame(self, now, crate::key_timing::in_view(caret, gutter, w, y0, body, lh));
            self.after_paint(bottom, len);
        }
        caret_rect
    }

    /// Also run when the previous frame is still current.
    fn after_paint(&self, bottom: u64, len: u64) {
        let tab = self.tab();
        // Not while the first file is still being opened.
        if tab.buf.opening == 0 || tab.buf.path.is_some() {
            crate::window::tidy_once();
        }
        // Fetch the neighbouring pages now, so scrolling or typing into them
        // does not wait for a busy disk.
        for p in [tab.view.top.checked_sub(PAGE), Some(bottom + PAGE), Some(bottom + 2 * PAGE)].into_iter().flatten() {
            if p < len {
                let _ = tab.buf.doc.snapshot().read(p, p + 1, UI);
            }
        }
    }
}

// Only a cache miss prevents reuse. A continuation has no number, and
// a file still being indexed must be displayable before the scan ends.
fn line_number(s: &fastedit_core::Snapshot, start: u64) -> Option<Option<u64>> {
    if start != 0 {
        let prev = start.checked_sub(s.enc.unit() as u64)?;
        if s.enc.count_breaks(&s.read(prev, start, UI)?, s.cr_only()) != 1 {
            return Some(None);
        }
    }
    match s.line_of(start, UI) {
        Some(n) => Some(Some(n + 1)),
        None if s.newlines().is_none() => Some(None),
        None => None,
    }
}

fn report_read(warning: &mut crate::diagnostics::ReadWarning, source: u64, waiting: bool, failed: bool) -> bool {
    // An in-flight retry is not evidence of recovery.
    if waiting && !failed {
        return false;
    }
    warning.update(failed.then_some(source))
}

fn status_width(w: f32, urgent: bool, right: &mut String) -> f32 {
    // Reserve 200 DIPs for warnings before showing position and encoding.
    const RIGHT: f32 = 380.0;
    if w < RIGHT + 200.0 && urgent {
        right.clear();
    }
    (w - if right.is_empty() { 2.0 * PAD } else { RIGHT }).max(0.0)
}

#[test]
fn status_reserves_space_for_warnings_only_when_needed() {
    let mut a = App::new(Default::default(), 96.0).unwrap();
    for width in [4.0, 300.0, 380.0, 400.0, 580.0] {
        for external in [None, Some("原檔已被更換")] {
            a.tab_mut().buf.external = external;
            let (left, mut right, urgent) = a.here().status(None, None, false);
            let room = status_width(width, urgent, &mut right);
            assert!(room >= 0.0);
            assert_eq!(left.contains("F5"), external.is_some());
            assert_eq!(right.is_empty(), width < 580.0 && external.is_some());
            if right.is_empty() {
                assert_eq!(room, (width - 2.0 * PAD).max(0.0));
            }
        }
    }
    a.tab_mut().buf.external = None;
    assert!(a.here().status(Some("工作階段提示"), None, false).2);
    assert!(a.here().status(None, None, true).2);
    a.tab_mut().buf.backup_warning = Some("無法備份".into());
    assert!(a.here().status(None, None, false).2);
    a.tab_mut().buf.backup_warning = None;
    a.tab_mut().buf.state = State::Incomplete;
    assert!(a.here().status(None, None, false).2);
}

#[test]
fn pending_clear_stays_visible_with_a_session_notice_and_a_tab_message() {
    use crate::session::DELAYED_CLEAR;
    let mut a = App::new(Default::default(), 96.0).unwrap();
    for notice in [None, Some("工作階段提示")] {
        for message in ["", "頁籤提示"] {
            a.tab_mut().buf.message = message.into();
            let (left, mut right, urgent) = a.here().status(notice, Some(DELAYED_CLEAR), false);
            assert_eq!(left.matches(DELAYED_CLEAR).count(), 1);
            assert!(urgent && left.starts_with(notice.unwrap_or(DELAYED_CLEAR)));
            assert!(left.contains(message));
            assert!(status_width(300.0, urgent, &mut right) > 200.0 && right.is_empty());
        }
    }
    let (left, _, _) = a.here().status(None, Some("一般訊息"), false);
    assert!(left.contains("頁籤提示") && !left.contains("一般訊息"));
}

#[test]
fn a_watch_failure_is_a_priority_notice_even_without_a_session_warning() {
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let (tab, token) = (a.id(), a.tab().buf.token);
    let stamp = crate::files::Stamp { len: 1, modified: 1, id: (1, 1), identity: None, encrypted: false };
    let path = format!(r"no-watch-{tab}\file").into();
    crate::resources::starved(|| assert!(!crate::watch::watch(tab, token, path, stamp, false)));
    let (left, mut right, urgent) = a.here().status(None, None, false);
    assert!(left.contains("無法監看") && urgent);
    assert!(status_width(300.0, urgent, &mut right) > 200.0 && right.is_empty());
}

#[test]
fn a_retry_in_progress_does_not_clear_a_read_failure() {
    let mut warning = crate::diagnostics::ReadWarning::default();
    assert!(report_read(&mut warning, 7, true, true));
    assert!(!report_read(&mut warning, 7, true, false));
    assert!(!report_read(&mut warning, 7, true, true));
    assert!(report_read(&mut warning, 8, true, true));
    assert!(!report_read(&mut warning, 8, false, false));
    assert!(report_read(&mut warning, 8, true, true));
}

#[test]
fn missing_line_number_pages_are_distinct_from_a_continuation_or_an_unbuilt_index() {
    use fastedit_core::{Access, Enc, Snapshot, Source};
    use std::sync::Arc;
    let area = crate::session::tests::Area::new();
    let path = area.0.join("numbers");
    let bytes = b"z\n".repeat(PAGE as usize);
    std::fs::write(&path, &bytes).unwrap();
    let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), bytes.len() as u64, Arc::new(|| {}));
    source.chunk(0, Access::Block).unwrap();
    let pending = Snapshot::from_source(source.clone(), Enc::Utf8);
    assert_eq!(line_number(&pending, 0), Some(Some(1)));
    assert_eq!(line_number(&pending, 2), Some(None));
    assert!(source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
    let indexed = Snapshot::from_source(source.clone(), Enc::Utf8);
    source.drop_pages();
    source.chunk(PAGE, Access::Block).unwrap();
    assert_eq!(line_number(&indexed, PAGE), None);
    source.chunk(0, Access::Block).unwrap();
    assert_eq!(line_number(&indexed, PAGE), Some(Some(PAGE / 2 + 1)));
    assert_eq!(line_number(&indexed, PAGE + 1), Some(None));
}

#[test]
fn a_column_waits_for_the_page_and_counts_code_points_after_the_signature() {
    use fastedit_core::{Access, Document, Enc, Snapshot, Source};
    use std::sync::Arc;
    let area = crate::session::tests::Area::new();
    let path = area.0.join("position.txt");
    let data = "\u{feff}A😀".as_bytes();
    std::fs::write(&path, data).unwrap();
    let file = std::fs::File::open(&path).unwrap();
    let source = Source::from_pinned(&path, file, data.len() as u64, Arc::new(|| {}));
    assert!(source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
    let mut a = App::new(Default::default(), 96.0).unwrap();
    let t = a.tab_mut();
    t.reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source.clone());
    t.buf.start = 3;
    t.view.caret = data.len() as u64;
    t.view.anchor = t.view.caret;
    source.drop_pages();
    let pending = a.here().status(None, None, false).1;
    assert!(pending.starts_with("第 1 行　"), "{pending}");
    source.chunk(0, Access::Block).unwrap();
    let ready = a.here().status(None, None, false).1;
    assert!(ready.starts_with("第 1 行，第 3 字　"), "{ready}");
    a.tab_mut().view.caret = 3;
    assert!(a.here().status(None, None, false).1.starts_with("第 1 行，第 1 字"));
}

impl Pane<'_> {
    fn status(&self, notice: Option<&str>, kept: Option<&str>, closing: bool) -> (String, String, bool) {
        let pct = || {
            let bytes = self.buf.progress.load(Ordering::Relaxed);
            #[cfg(feature = "bench")]
            if self.buf.state == State::Copying {
                crate::window::trace::copy_progress(bytes);
            }
            bytes * 100 / self.buf.source.len().max(1)
        };
        // First, so that no narrow window cuts it off.
        // An ordinary tab message cannot supersede a pending clear, even
        // when a separate session notice already has the first position.
        let delayed = kept.filter(|s| s.starts_with(crate::session::DELAYED_CLEAR));
        let mut left: Vec<String> = notice.into_iter().chain(delayed).map(String::from).collect();
        if closing {
            left.push("存檔完成後會關閉".into());
        }
        if crate::watch::unavailable(self.tab, self.buf.token) {
            left.push("⚠ 暫時無法監看外部變更".into());
        }
        if let Some(e) = self.buf.external {
            left.push(format!("⚠ {e}，按 F5 重新載入"));
        }
        let urgent = !left.is_empty() || self.buf.state == State::Incomplete
            || self.buf.temporary || self.buf.backup_warning.is_some()
            || (self.buf.message.is_empty() && kept.is_some());
        match self.buf.state {
            State::Loading if self.buf.source.len() > 1 << 20 => left.push(format!("背景載入 {}%", pct())),
            State::Copying => left.push(copy_status(pct())),
            State::ReadOnly => left.push("大型檔案，唯讀檢視".into()),
            State::Incomplete => left.push("檔案未核對，按 F5 重新載入".into()),
            _ => {}
        }
        if self.buf.temporary {
            left.push("暫時檔案，關閉後不保留".into());
        }
        if let Some(why) = &self.buf.backup_warning {
            left.push(why.clone());
        }
        if self.buf.fixed.is_some() || self.buf.read_only {
            left.push("唯讀".into());
        }
        if self.buf.locked && self.buf.fixed.is_none() {
            left.push("Windows 唯讀".into());
        }
        if !self.buf.message.is_empty() {
            left.push(self.buf.message.clone());
        } else if let Some(k) = kept.filter(|_| delayed.is_none()) {
            left.push(k.to_string());
        }
        if crate::diagnostics::missed() {
            left.push("部分診斷日誌未能寫入".into());
        }
        if self.buf.parked.is_some() {
            return (left.join("　"), self.enc().name().to_string(), urgent);
        }
        let line = self.snap().line_of(self.view.caret, UI);
        // Match open requests: one-based Unicode code points after the BOM.
        // Keep the status bar cheap on huge lines. A cache miss is not column 1.
        let col = line.and_then(|n| {
            let start = self.snap().line_start(n, UI)?.max(self.buf.start);
            let bytes = self.view.caret.checked_sub(start)?;
            if bytes / self.enc().unit() as u64 >= 1 << 16 {
                return None;
            }
            let b = self.snap().read(start, self.view.caret, UI)?;
            Some(char::decode_utf16(self.enc().decode(&b).text).count() as u64)
        });
        let col = match (line, col) {
            (Some(n), Some(c)) => format!("第 {} 行，第 {} 字", commas(n + 1), commas(c + 1)),
            (Some(n), _) => format!("第 {} 行", commas(n + 1)),
            _ => format!("位置 {}", commas(self.view.caret)),
        };
        let (a, b) = self.view.selection();
        let sel = if a < b { format!("（選取 {}）", size(b - a)) } else { String::new() };
        let eol = if self.snap().cr_only() {
            "CR"
        } else if self.buf.source.index().is_some_and(|index| index.mixed) {
            "混合換行"
        } else if self.buf.crlf {
            "CRLF"
        } else {
            "LF"
        };
        let signature = if self.buf.start > 0 { " BOM" } else { "" };
        (left.join("　"), format!("{col}{sel}　{}　{}{signature}　{eol}", size(self.snap().len()), self.enc().name()), urgent)
    }
}
