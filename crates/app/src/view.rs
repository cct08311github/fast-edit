//! One picture of a document: where it is scrolled to, the caret, and the rows laid
//! out for it. It holds nothing of the document itself, which two views may share;
//! `Pane` puts a view, its document and the window together for as long as needed.
use crate::app::Modal;
use crate::edit::Cmd;
use crate::gfx::{self, Gfx};
use crate::tab::Buffer;
use crate::text;
use fastedit_core::encoding::Decoded;
use fastedit_core::{Access, Enc, Snapshot};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub const UI: Access = Access::Cached;
pub const STATUS_H: f32 = 26.0;
pub const FIND_H: f32 = 38.0;
pub const PAD: f32 = 8.0;

/// [start, end) becomes [start, after).
pub(crate) type Span = (u64, u64, u64);

#[derive(Clone, Copy)]
pub(crate) struct Shift {
    pub revision: u64,
    pub span: Span,
    /// A grouped edit can only undo to the start of the group. At
    /// that point the earlier deletions in this group are undone too.
    pub group: Option<(u64, Span)>,
}

fn shifted(old: u64, (start, end, after): Span) -> u64 {
    if old >= end { after + (old - end) } else { old.min(start) }
}

/// A mouse position starts in the displayed layout. Before a queued
/// edit changes that layout we resolve the exact byte it points at.
pub enum Point {
    Row { start: u64, x: f32 },
    /// Remember offsets lost in a deletion and verified conversions
    /// only until this command runs. Revision IDs are never recycled.
    Tracked { at: u64, known: BTreeMap<u64, u64> },
}

impl Point {
    pub(crate) fn tracked(at: u64) -> Self {
        Self::Tracked { at, known: BTreeMap::new() }
    }

    pub(crate) fn offset(&self, current: u64) -> Option<u64> {
        match self {
            Point::Row { .. } => None,
            Point::Tracked { at, known } => Some(*known.get(&current).unwrap_or(at)),
        }
    }

    pub(crate) fn shift(&mut self, Shift { revision, span, group }: Shift) {
        if let Point::Tracked { at, known } = self {
            let old = *known.get(&revision).unwrap_or(at);
            let (start, end, _) = span;
            if (start..end).contains(&old) {
                let (id, offset) = group.map_or((revision, old), |(id, undo)| (id, shifted(old, undo)));
                // A later Delete at the same boundary must not replace
                // the first character the user actually pointed to.
                known.entry(id).or_insert(offset);
            }
            *at = shifted(old, span);
        }
    }
}

/// Rows kept laid out, in number and in UTF-16 units.
const TEXT_ROWS: usize = 1500;
const TEXT_UNITS: usize = 400_000;

pub struct Text {
    pub dec: Decoded,
    pub line: gfx::Line,
}

impl Text {
    /// A cut ends at the next row's first caret stop. The last position
    /// still on this row is the start of its last shaped cluster.
    fn last_unit(&self, cut: bool) -> usize {
        let n = self.dec.text.len();
        if cut && n > 0 { self.line.cluster(n - 1).0.min(n - 1) } else { n }
    }
    fn at_x(&self, from: u64, cut: bool, x: f32) -> u64 {
        let unit = self.line.unit_at(x);
        let at = if unit >= self.dec.text.len().saturating_sub(1) { unit.min(self.last_unit(cut)) } else { unit };
        from + self.dec.offsets[at] as u64
    }
}

struct PaintedRow {
    text: Weak<Text>,
    y: f32,
    from: u64,
    cut: bool,
}

/// Compare immutable text identities without keeping old rows alive.
pub(crate) enum RowChanges {
    Same,
    Edited(Vec<(usize, Weak<Text>)>),
    Resized,
}

#[derive(Clone)]
pub struct Row {
    pub start: u64,
    /// Content without a byte order mark and without the line ending.
    pub from: u64,
    pub to: u64,
    pub next: Option<u64>,
    pub text: Rc<Text>,
    // Present only while an old frame still occupies the cache.
    deferred: Option<Vec<u8>>,
}
impl Row {
    pub fn x(&self, off: u64) -> f32 {
        self.text.line.x_of(self.unit(off))
    }
    pub fn unit(&self, off: u64) -> usize {
        self.text.dec.unit_at((off.clamp(self.from, self.to) - self.from) as usize)
    }
    pub fn offset(&self, unit: usize) -> u64 {
        self.from + self.text.dec.offsets[unit.min(self.text.dec.text.len())] as u64
    }
    pub fn at_x(&self, x: f32) -> u64 {
        self.text.at_x(self.from, self.next == Some(self.to), x)
    }
    pub fn end(&self) -> u64 {
        if self.next == Some(self.to) { self.offset(self.text.last_unit(true)) } else { self.to }
    }
}

pub struct View {
    pub top: u64,
    pub x: f32,
    pub caret: u64,
    pub anchor: u64,
    pub goal_x: Option<f32>,
    pub reveal: bool,
    /// A reload will restore the old caret after scanning unless the user has moved it.
    pub reload_position: bool,
    pub queue: VecDeque<Cmd>,
    /// Laid out rows by their exact bytes, with the frame that last used them.
    texts: HashMap<Vec<u8>, (u64, Rc<Text>)>,
    /// UTF-16 units of all rows in `texts`.
    units: usize,
    pub frame: u64,
    pub read_warning: crate::diagnostics::ReadWarning,
    /// The rows on screen: where each starts, and its y.
    pub rows: Vec<(u64, f32)>,
    // Keep the displayed geometry, but never pin an evicted layout.
    previous: Vec<PaintedRow>,
    // A horizontal wheel or DPI message may precede the next paint.
    displayed: Option<(f32, f32)>,
    // Splices since the last paint, for mouse messages before WM_PAINT.
    changes: Vec<Shift>,
    trimmed: Option<u64>,
    pub gutter: f32,
    pub comp: Option<(Vec<u16>, usize)>,
    /// For the scroll bar: position, page and range.
    pub scroll: (u64, u64, u64),
    pub find_cancel: Arc<AtomicBool>,
    pub find_note: String,
}

impl Default for View {
    fn default() -> View {
        View {
            top: 0,
            x: 0.0,
            caret: 0,
            anchor: 0,
            goal_x: None,
            reveal: false,
            reload_position: false,
            queue: VecDeque::new(),
            texts: HashMap::new(),
            units: 0,
            frame: 0,
            read_warning: Default::default(),
            rows: vec![],
            previous: vec![],
            displayed: None,
            changes: vec![],
            trimmed: None,
            gutter: 50.0,
            comp: None,
            scroll: (0, 1, 1),
            find_cancel: Default::default(),
            find_note: String::new(),
        }
    }
}

impl View {
    /// Search matches and counts describe exactly one document revision.
    pub fn invalidate_find(&mut self) {
        self.find_cancel.store(true, Ordering::Relaxed);
        self.find_note.clear();
    }

    /// Goes back to the start of another document.
    pub fn reset(&mut self) {
        // Tab::replace_bytes already cancelled searches on the old source.
        self.read_warning = Default::default();
        // Layouts are keyed by bytes alone, and the encoding may differ now.
        self.forget_texts();
        (self.top, self.x, self.caret, self.anchor) = (0, 0.0, 0, 0);
        self.rows.clear();
        self.queue.clear();
        self.goal_x = None;
        self.reveal = false;
        self.reload_position = false;
        self.comp = None;
    }
    pub(crate) fn forget_frame(&mut self) {
        // Never interpret an old row at the next frame's origin or DPI.
        self.rows.clear();
        self.previous.clear();
        self.displayed = None;
        self.changes.clear();
    }
    pub fn forget_texts(&mut self) {
        self.texts.clear();
        self.forget_frame();
        self.trimmed = None;
        self.units = 0;
    }
    pub fn clear_texts(&mut self) {
        self.forget_texts();
        self.reveal = true;
    }
    #[cfg(feature = "bench")]
    pub fn pending(&self) -> usize {
        self.queue.len()
    }
    /// Cached layouts: rows, and their UTF-16 units.
    #[cfg(feature = "bench")]
    pub fn layouts(&self) -> (usize, usize) {
        (self.texts.len(), self.units)
    }
    /// Forgets the layouts and gives their memory back.
    pub fn drop_layouts(&mut self) {
        self.forget_texts();
        self.texts.shrink_to_fit();
        self.previous.shrink_to_fit();
        self.changes.shrink_to_fit();
    }

    pub(crate) fn text_origin(&self) -> f32 {
        self.gutter + PAD - self.x
    }

    /// A newly decoded row must be painted even if it reuses some layouts.
    pub(crate) fn visible_rows<'a>(&mut self, dpi: f32, rows: impl Iterator<Item = (&'a mut Row, f32)>) -> RowChanges {
        let mut changes = RowChanges::Same;
        self.displayed = Some((self.text_origin(), dpi));
        self.rows.clear();
        self.changes.clear();
        let mut deferred = Vec::new();
        for (i, (row, y)) in rows.enumerate() {
            self.rows.push((row.start, y));
            let hint = PaintedRow { text: Rc::downgrade(&row.text), y, from: row.from, cut: row.next == Some(row.to) };
            if let Some(last) = self.previous.get_mut(i) {
                if !last.text.ptr_eq(&hint.text) {
                    match &mut changes {
                        RowChanges::Same => changes = RowChanges::Edited(vec![(i, last.text.clone())]),
                        RowChanges::Edited(rows) => rows.push((i, last.text.clone())),
                        RowChanges::Resized => {}
                    }
                }
                if let Some(text) = last.text.upgrade() {
                    row.text.line.reuse(&text.line);
                }
                *last = hint;
            } else {
                changes = RowChanges::Resized;
                self.previous.push(hint);
            }
            if let Some(bytes) = row.deferred.take() {
                deferred.push((i, bytes, &mut row.text));
            }
        }
        if self.previous.len() != self.rows.len() {
            changes = RowChanges::Resized;
        }
        self.previous.truncate(self.rows.len());
        if !deferred.is_empty() {
            // All hints have been consumed. Even when two tall viewports
            // do not fit together, keep the current one for the next key.
            self.trim(self.frame);
            for (i, bytes, text) in deferred {
                if let Some((_, first)) = self.texts.get(&bytes) {
                    // Another deferred row with identical bytes got here first.
                    *text = first.clone();
                    self.previous[i].text = Rc::downgrade(text);
                } else if self.fits(text.dec.text.len()) {
                    self.cache(bytes, text);
                }
            }
        }
        changes
    }

    fn cache(&mut self, bytes: Vec<u8>, text: &Rc<Text>) {
        debug_assert!(self.fits(text.dec.text.len()) && !self.texts.contains_key(&bytes));
        self.units += text.dec.text.len();
        self.texts.insert(bytes, (self.frame, text.clone()));
    }

    fn retain_texts(&mut self, mut keep: impl FnMut(u64, &Text) -> bool) {
        self.texts.retain(|_, (frame, row)| {
            if keep(*frame, row) { return true }
            self.units -= row.dec.text.len();
            false
        });
    }

    pub fn forget_failed_texts(&mut self) {
        self.retain_texts(|_, row| !row.line.layout_failed());
        // This paint actually displayed the other rows. Keep their hit
        // positions together with the origin and scale used to draw them,
        // but never reuse the incomplete frame on the next paint.
        self.previous.clear();
        self.changes.clear();
    }

    pub(crate) fn before_splice(&mut self, shift: Shift) {
        // A hidden window can go arbitrarily long without painting.
        // Discard obsolete geometry rather than grow an edit log.
        if self.changes.len() >= 1024 {
            self.forget_frame();
        } else if !self.previous.is_empty() && (!self.rows.is_empty() || !self.changes.is_empty()) {
            self.changes.push(shift);
        }
    }

    fn trim(&mut self, oldest: u64) {
        #[cfg(any(test, feature = "bench"))]
        let (start, rows, mut slots) = (std::time::Instant::now(), self.texts.len(), 0);
        self.retain_texts(|frame, _row| {
            #[cfg(any(test, feature = "bench"))]
            if frame < oldest {
                slots += _row.line.laid_out();
            }
            frame >= oldest
        });
        #[cfg(any(test, feature = "bench"))]
        crate::key_timing::record_trim(start.elapsed(), rows - self.texts.len(), slots);
        self.trimmed = Some(self.frame);
    }

    fn fits(&self, n: usize) -> bool {
        self.texts.len() < TEXT_ROWS && n <= TEXT_UNITS.saturating_sub(self.units)
    }

    /// Never grow the cache past either bound, even when one viewport
    /// alone is too large. Such rows can still be drawn in this frame.
    fn room(&mut self, n: usize) -> bool {
        if !self.fits(n) && self.trimmed != Some(self.frame) {
            self.trim(self.frame.saturating_sub(1));
        }
        self.fits(n)
    }

    /// Neither IME composition nor edits waiting for data have reached
    /// the document revision that a save or backup can protect.
    pub fn pending_edits(&self) -> bool {
        self.comp.is_some() || self.queue.iter().any(Cmd::changes_text)
    }

    pub fn selection(&self) -> (u64, u64) {
        (self.caret.min(self.anchor), self.caret.max(self.anchor))
    }
    /// Positions on screen may lie past the end once the content is shorter.
    pub fn shrunk(&mut self, len: u64) {
        self.top = self.top.min(len);
        self.rows.clear();
    }
    pub fn pan(&mut self, d: f32) {
        self.x = (self.x + d).max(0.0);
    }
}

/// A view at work: with its document, and what of the window it needs.
pub struct Pane<'a> {
    pub buf: &'a mut Buffer,
    pub view: &'a mut View,
    /// The tab both belong to.
    pub tab: u64,
    pub gfx: &'a Gfx,
    pub hwnd: HWND,
    pub dpi: f32,
    pub size: (u32, u32),
    /// Height of what lies above the text.
    pub head: f32,
    pub blink: &'a mut bool,
    pub modals: &'a mut VecDeque<Modal>,
    pub(crate) after_cut: &'a mut Vec<(u64, u64)>,
    pub background: bool,
    /// Mouse commands counted from the back of the current queue drain.
    pub(crate) clicks: Option<Vec<usize>>,
}

impl Pane<'_> {
    pub fn snap(&self) -> &Snapshot {
        self.buf.doc.snapshot()
    }
    pub fn enc(&self) -> Enc {
        self.snap().enc
    }

    // ---- Layout --------------------------------------------------------------------

    pub fn dip(&self, px: u32) -> f32 {
        px as f32 * 96.0 / self.dpi
    }
    pub fn body(&self) -> f32 {
        (self.dip(self.size.1) - self.head - STATUS_H).max(0.0)
    }
    pub fn visible(&self) -> usize {
        (self.body() / self.gfx.line_height) as usize
    }

    pub fn row(&mut self, start: u64) -> Option<Row> {
        let (s, v) = (self.buf.doc.snapshot(), &mut *self.view);
        let next = s.next_row(start, UI)?;
        let end = next.unwrap_or(s.len());
        let from = start.max(self.buf.start.min(end));
        let mut b = s.read(from, end, UI)?;
        let e = s.enc;
        if next.is_some() && e.after_last_break(&b, s.cr_only()) == Some(b.len()) {
            b.truncate(b.len() - e.unit());
            if !s.cr_only() && b.len() >= e.unit() && e.decode(&b[b.len() - e.unit()..]).text == [13] {
                b.truncate(b.len() - e.unit());
            }
        }
        let to = from + b.len() as u64;
        if let Some((used, t)) = v.texts.get_mut(&b) {
            *used = v.frame;
            return Some(Row { start, from, to, next, text: t.clone(), deferred: None });
        }
        let dec = e.decode(&b);
        // Control characters get visible stand-ins of the same length.
        let shown = text::shown(&dec.text);
        let marks = text::marks(&dec.text, &shown);
        let mut line = self.gfx.line(shown);
        line.marks = marks;
        let text = Rc::new(Text { line, dec });
        let deferred = if v.room(text.dec.text.len()) {
            v.cache(b, &text);
            None
        } else {
            Some(b)
        };
        Some(Row { start, from, to, next, text, deferred })
    }

    pub(crate) fn hit_byte(&mut self, point: &Point) -> Option<u64> {
        let &Point::Row { start, x } = point else {
            return Some(point.offset(self.buf.doc.revision())?.min(self.snap().len()));
        };
        let start = start.min(self.snap().len());
        let row = self.row(self.snap().row_start(start, UI)?)?;
        // If the cut has moved, x was measured from the old
        // start. The gutter still belongs to the original row.
        let origin = if row.start == start { 0.0 } else { row.x(start) };
        Some(row.at_x(origin + x.max(0.0)))
    }

    /// An edit since the last paint can move a word cut past the old top.
    /// Keep the old byte visible without inventing a short first row.
    pub(crate) fn align_top(&mut self) -> Option<()> {
        self.view.top = self.aligned_top()?;
        Some(())
    }

    fn aligned_top(&self) -> Option<u64> {
        let top = self.view.top;
        if top > 0 && self.view.reveal {
            return self.snap().row_start(top, UI);
        }
        Some(top)
    }

    /// First row below the viewport, or Some(None) when the end fits.
    fn below_from(&self, mut at: u64) -> Option<Option<u64>> {
        for _ in 0..self.visible() {
            match self.snap().next_row(at, UI)? {
                Some(n) => at = n,
                None => return Some(None),
            }
        }
        Some(Some(at))
    }

    pub(crate) fn scroll(&mut self, steps: &mut i64) -> Option<()> {
        if *steps == 0 {
            return Some(());
        }
        self.align_top()?;
        self.view.reveal = false;
        *steps = (*steps).clamp(-10_000, 10_000);
        let direction = steps.signum();
        // Walk the bottom edge with the top instead of rescanning the
        // entire screen for each step of a wheel gesture.
        let mut below = if direction > 0 { self.below_from(self.view.top)? } else { None };
        while *steps != 0 {
            let next = if direction < 0 {
                self.snap().prev_row(self.view.top, UI)?
            } else if below.is_some() {
                self.snap().next_row(self.view.top, UI)?
            } else {
                break;
            };
            let Some(next) = next else { break };
            // A cache miss returns to the command queue. Commit the step
            // and its count together before requesting another page.
            self.view.top = next;
            *steps -= direction;
            if *steps != 0 {
                if let Some(at) = below {
                    below = self.snap().next_row(at, UI)?;
                }
            }
        }
        Some(())
    }

    /// Scrolls so the caret can be seen. `None` while its page is being read.
    pub fn show_caret(&mut self) -> Option<()> {
        let row = self.snap().row_start(self.view.caret, UI)?;
        let n = self.visible().max(1);
        // A miss must retry the whole scroll, including filling the last
        // screen. A partially committed top would make the caret look visible.
        let mut top = if row > self.view.top { self.aligned_top()? } else { self.view.top };
        if row < top {
            let near = (0..3).try_fold(row, |at, _| self.snap().next_row(at, UI)?.or(Some(at)))? >= top;
            top = self.up(row, if near { 0 } else { n / 2 })?;
        } else {
            let (mut at, mut i) = (top, 0);
            while at < row && i < n + 3 {
                match self.snap().next_row(at, UI)? {
                    Some(t) => at = t,
                    None => break,
                }
                i += 1;
            }
            if at != row {
                top = self.up(row, n / 2)?;
                if top > 0 && self.below_from(top)?.is_none() {
                    // Near the end, fill the screen instead of centering.
                    let last = self.snap().row_start(self.snap().len(), UI)?;
                    top = self.up(last, n - 1)?;
                }
            } else if i >= n {
                top = self.up(row, n - 1)?;
            }
        }
        let x = self.row(row)?.x(self.view.caret);
        self.view.top = top;
        let w = (self.dip(self.size.0) - self.view.gutter - 2.0 * PAD).max(0.0);
        let margin = (self.gfx.char_width * 4.0).min(w / 4.0);
        if x - self.view.x < 0.0 {
            self.view.x = (x - margin).max(0.0);
        } else if x - self.view.x > w - margin {
            self.view.x = x - w + margin;
        }
        self.view.reveal = false;
        Some(())
    }
    fn up(&self, mut row: u64, n: usize) -> Option<u64> {
        for _ in 0..n {
            match self.snap().prev_row(row, UI)? {
                Some(p) => row = p,
                None => break,
            }
        }
        Some(row)
    }

    /// The row under a point given in pixels, and the x position inside it.
    pub fn hit(&self, px: i32, py: i32) -> Option<Point> {
        let (origin, dpi) = self.view.displayed.unwrap_or((self.view.text_origin(), self.dpi));
        let (x, y) = (px as f32 * 96.0 / dpi - origin, py as f32 * 96.0 / dpi);
        if self.view.rows.is_empty() && !self.view.changes.is_empty() {
            let i = self.view.previous.partition_point(|r| r.y <= y).saturating_sub(1);
            let row = self.view.previous.get(i)?;
            let mut point = Point::tracked(row.text.upgrade()?.at_x(row.from, row.cut, x));
            for &shift in &self.view.changes {
                point.shift(shift);
            }
            return Some(point);
        }
        let i = self.view.rows.partition_point(|r| r.1 <= y).max(1) - 1;
        Some(Point::Row { start: self.view.rows.get(i)?.0, x })
    }
    /// -1 above the text, 1 below it.
    pub fn beyond(&self, py: i32) -> i64 {
        let y = py as f32 * 96.0 / self.dpi;
        (y > self.head + self.body()) as i64 - (y < self.head) as i64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::App;
    use fastedit_core::{Document, Source};

    #[test]
    fn row_changes_compare_shapes_and_refresh_hit_positions_even_when_text_is_the_same() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let source = Source::from_bytes(b"aa\naa\nbb".to_vec(), Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        let mut first = p.row(0).unwrap();
        let mut second = p.row(3).unwrap();
        let mut last = p.row(6).unwrap();
        assert!(Rc::ptr_eq(&first.text, &second.text));
        assert!(matches!(p.view.visible_rows(96.0, [(&mut first, 28.0)].into_iter()), RowChanges::Resized));
        assert!(matches!(p.view.visible_rows(96.0, [(&mut second, 32.0)].into_iter()), RowChanges::Same));
        // Scroll and scale are compared separately by the painter.
        assert_eq!(p.view.rows, [(3, 32.0)]);
        assert_eq!((p.view.previous[0].from, p.view.previous[0].y), (3, 32.0));
        let hit = p.hit(58, 32).unwrap();
        assert_eq!(p.hit_byte(&hit), Some(3));
        let RowChanges::Edited(changed) = p.view.visible_rows(96.0, [(&mut last, 32.0)].into_iter()) else {
            panic!("a different text should be repainted");
        };
        assert_eq!(changed.len(), 1);
        assert_eq!(changed[0].0, 0);
        assert!(changed[0].1.ptr_eq(&Rc::downgrade(&second.text)));
        assert!(matches!(p.view.visible_rows(96.0, std::iter::empty()), RowChanges::Resized));
        assert!(p.hit(58, 32).is_none());
    }

    #[test]
    fn trim_reports_only_removed_rows_and_initialized_slots() {
        use crate::key_timing::take_layouts;
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let bytes = format!("{}\n{}\ncc\nkeep", "a".repeat(800), "b".repeat(800)).into_bytes();
        let source = Source::from_bytes(bytes, Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        p.view.frame = 1;
        let first = p.row(0).unwrap();
        first.text.line.cluster(0);
        first.text.line.cluster(400);
        first.text.line.cluster(720);
        assert_eq!(first.text.line.laid_out(), 3);
        let second = p.row(first.next.unwrap()).unwrap();
        assert_eq!(second.text.line.laid_out(), 0);
        let short = p.row(second.next.unwrap()).unwrap();
        assert_eq!(short.text.line.laid_out(), 1);
        p.view.frame = 2;
        let kept = p.row(short.next.unwrap()).unwrap();
        assert_eq!(kept.text.line.laid_out(), 1);
        take_layouts();
        p.view.trim(2);
        let stats = take_layouts();
        assert_eq!((stats.trims, stats.rows, stats.slots), (1, 3, 4));
        assert_eq!((p.view.texts.len(), p.view.units), (1, 4));
        assert!(Rc::ptr_eq(&p.row(kept.start).unwrap().text, &kept.text));
        p.view.trim(2);
        let stats = take_layouts();
        assert_eq!((stats.trims, stats.rows, stats.slots), (1, 0, 0));
    }

    #[test]
    fn cached_text_is_limited_by_length() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        // 400 different rows of one long line.
        let bytes: Vec<u8> = (0..400).flat_map(|i| format!("{i:08}").repeat(256).into_bytes()).collect();
        let source = Source::from_bytes(bytes, Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        let mut at = Some(0);
        while let Some(start) = at.filter(|&s| s < p.snap().len()) {
            p.view.frame += 1;
            at = p.row(start).unwrap().next;
            assert_eq!(p.view.units, p.view.texts.values().map(|t| t.1.dec.text.len()).sum::<usize>());
            assert!(p.view.units <= TEXT_UNITS);
        }
        p.view.clear_texts();
        assert_eq!(p.view.units, 0);
    }

    #[test]
    fn a_single_frame_never_overfills_the_cache_or_hides_uncached_text() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        for (count, width) in [(TEXT_ROWS + 7, 8), (TEXT_UNITS / 2000 + 7, 2000)] {
            let mut bytes = Vec::new();
            for i in 0..count {
                bytes.extend_from_slice(format!("{i:0width$}\n").as_bytes());
            }
            let source = Source::from_bytes(bytes, Enc::Utf8);
            app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
            let mut p = app.here();
            let mut pos = 0;
            for i in 0..count {
                let row = p.row(pos).unwrap();
                assert_eq!(String::from_utf16(&row.text.dec.text).unwrap(), format!("{i:0width$}"));
                assert!(p.view.units <= TEXT_UNITS && p.view.texts.len() <= TEXT_ROWS);
                pos = row.next.unwrap();
            }
            assert_eq!(pos, p.snap().len());
            assert_eq!(p.view.units, p.view.texts.values().map(|t| t.1.dec.text.len()).sum::<usize>());
            assert!(p.view.texts.len() < count);
        }
    }

    #[test]
    fn duplicate_rows_deferred_by_the_row_limit_share_one_cache_entry() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let count = TEXT_ROWS / 2 + 10;
        let bytes = (0..count * 2).flat_map(|i| format!("{:08}\n", i.min(count * 2 - 2)).into_bytes()).collect();
        let source = Source::from_bytes(bytes, Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        for frame in 0..2 {
            p.view.frame += 1;
            let mut rows: Vec<_> = (0..count).map(|i| p.row(((frame * count + i) * 9) as u64).unwrap()).collect();
            if frame == 1 {
                assert!(rows[count - 2..].iter().all(|r| r.deferred.is_some()));
            }
            p.view.visible_rows(p.dpi, rows.iter_mut().map(|row| (row, 0.0)));
            if frame == 1 {
                assert!(Rc::ptr_eq(&rows[count - 2].text, &rows[count - 1].text));
                assert_eq!(p.view.texts.len(), count - 1);
                assert_eq!(p.view.units, (count - 1) * 8);
            }
            drop(rows);
            assert!(p.view.previous.iter().all(|hint| hint.text.upgrade().is_some()));
        }
    }

    #[test]
    fn tall_view_keeps_the_latest_frame_even_when_two_do_not_fit() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let count = TEXT_UNITS / 2048 / 2 + 10;
        let mut bytes = vec![b'a'; count * 2048];
        for (i, row) in bytes.chunks_exact_mut(2048).enumerate() {
            row[1400..1408].copy_from_slice(format!("{i:08}").as_bytes());
        }
        let source = Source::from_bytes(bytes, Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        for frame in 1..=5 {
            p.view.frame = frame;
            let mut rows: Vec<_> = (0..count).map(|i| p.row(i as u64 * 2048).unwrap()).collect();
            p.view.visible_rows(p.dpi, rows.iter_mut().map(|row| (row, 0.0)));
            assert!(p.view.units <= TEXT_UNITS);
            for row in &rows {
                if frame > 1 {
                    assert!(row.text.line.laid_out() > 0);
                }
                row.x(row.start + 400);
            }
            drop(rows);
            assert!(p.view.previous.iter().all(|hint| hint.text.upgrade().is_some()));
            p.push(Cmd::Insert("x".into(), fastedit_core::EditKind::Typing));
        }
        let mut row = p.row(2048).unwrap();
        p.view.visible_rows(p.dpi, [(&mut row, 0.0)].into_iter());
        assert_eq!(p.view.previous.len(), 1);
        assert_eq!(p.view.rows, [(2048, 0.0)]);
    }

    #[test]
    fn clearing_layouts_and_an_overlong_edit_log_retire_hit_geometry_until_repaint() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let source = Source::from_bytes(b"hello".to_vec(), Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        for mode in ["clear", "changes"] {
            let mut row = p.row(0).unwrap();
            p.view.visible_rows(p.dpi, [(&mut row, 0.0)].into_iter());
            assert!(p.hit(32, 0).is_some());
            match mode {
                "clear" => p.view.clear_texts(),
                _ => {
                    for revision in 0..=1024 {
                        p.view.before_splice(Shift { revision, span: (0, 0, 1), group: None });
                        p.view.shrunk(5);
                    }
                }
            }
            p.view.gutter += 20.0;
            p.dpi *= 1.25;
            assert!(p.hit(32, 0).is_none(), "{mode}");
            assert!(p.view.previous.is_empty() && p.view.rows.is_empty() && p.view.changes.is_empty());
        }
    }

    #[test]
    fn a_partial_paint_keeps_the_actual_origin_and_scale_until_the_next_frame() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let source = Source::from_bytes(b"hello".to_vec(), Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        let mut row = p.row(0).unwrap();
        p.view.visible_rows(p.dpi, [(&mut row, 0.0)].into_iter());
        let Some(Point::Row { start, x }) = p.hit(88, 1) else { panic!("missing row") };
        p.view.forget_failed_texts();
        p.view.gutter += 20.0;
        p.dpi *= 1.25;
        let Some(Point::Row { start: same, x: offset }) = p.hit(88, 1) else { panic!("lost painted row") };
        assert_eq!((same, offset), (start, x));
        assert!(p.view.previous.is_empty() && p.view.changes.is_empty());
        p.view.visible_rows(p.dpi, [(&mut row, 0.0)].into_iter());
        assert!(matches!(p.hit(88, 1), Some(Point::Row { x: next, .. }) if next != x));
        p.view.clear_texts();
        assert!(p.hit(88, 1).is_none());
    }

    #[test]
    fn shifted_rows_reuse_shapes_but_not_old_click_positions() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let mut bytes = b" id=1234 | abcdef | 2026-01-01 code=closed ".repeat(240);
        let source = Source::from_bytes(bytes.clone(), Enc::Utf8);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source);
        let mut p = app.here();
        let mut reused = 0;
        for input in ["x", "a", "中", " ", "b", "文", "x", "z"] {
            p.view.frame += 1;
            let mut first = p.row(0).unwrap();
            let mut row = p.row(first.next.unwrap()).unwrap();
            assert_eq!(row.start, 2048);
            p.view.visible_rows(p.dpi, [(&mut first, 0.0), (&mut row, 21.0)].into_iter());
            reused += usize::from(row.text.line.laid_out() > 0);
            let cursor = row.start + 407;
            let x = row.x(cursor);
            assert_eq!(row.at_x(x), cursor);
            assert_eq!(row.text.dec.text, Enc::Utf8.decode(&bytes[2048..4096]).text);
            let caret = p.view.caret as usize;
            p.push(Cmd::Insert(input.into(), fastedit_core::EditKind::Typing));
            bytes.splice(caret..caret, input.bytes());
            assert!(p.view.rows.is_empty());
            assert_eq!(p.snap().read(0, p.snap().len(), UI).unwrap(), bytes);
        }
        assert!(reused > 0);
        let weak = p.view.previous[1].text.clone();
        p.view.drop_layouts();
        assert!(weak.upgrade().is_none() && p.view.previous.is_empty());
    }

    #[test]
    fn a_miss_while_filling_the_last_screen_retries_from_the_original_top() {
        use fastedit_core::{rows::CUT, source::PAGE};
        let area = crate::session::tests::Area::new();
        let path = area.0.join("last-view");
        let len = PAGE as u64 + 2 * CUT;
        std::fs::write(&path, vec![b'a'; len as usize]).unwrap();
        let source = Source::from_pinned(&path, std::fs::File::open(&path).unwrap(), len, Arc::new(|| {}));
        assert!(source.build_index(Enc::Utf8, 1, &Default::default(), &|_| {}));
        source.drop_pages();
        source.chunk(0, Access::Block).unwrap();
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        app.size = (720, 540);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Utf8)), source.clone());
        let mut p = app.here();
        let n = p.visible() as u64;
        assert!((16..64).contains(&n));
        let at = PAGE as u64 - 4 * CUT;
        (p.view.caret, p.view.anchor, p.view.reveal) = (at, at, true);
        assert_eq!(p.snap().row_start(at, UI), Some(at));
        assert!(p.show_caret().is_none());
        assert!(p.view.reveal);
        assert_eq!(p.view.top, 0);
        source.chunk(PAGE as u64, Access::Block).unwrap();
        p.show_caret().unwrap();
        let retried = p.view.top;
        assert!(!p.view.reveal);
        assert_eq!(retried, len - n * CUT);
        (p.view.top, p.view.reveal) = (0, true);
        p.show_caret().unwrap();
        assert_eq!(p.view.top, retried);
    }

    #[test]
    fn reinterpreting_the_same_source_and_a_late_scan_both_retire_layouts() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let bytes = vec![0xA4, 0xA4, 0xA4, 0xE5];
        let source = Source::from_bytes(bytes.clone(), Enc::Gb18030);
        app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), Enc::Gb18030)), source);
        let old = app.here().row(0).unwrap().text;
        assert_eq!(old.dec.text, Enc::Gb18030.decode(&bytes).text);
        app.tab_mut().set_encoding(Enc::Big5);
        let new = app.here().row(0).unwrap().text;
        assert_eq!(new.dec.text, Enc::Big5.decode(&bytes).text);
        assert_ne!(old.dec.text, new.dec.text);
        assert!(!Rc::ptr_eq(&old, &new));
        app.scanned(0, crate::files::Scan::Done { enc: Enc::Gb18030, stray: false }, None);
        let detected = app.here().row(0).unwrap().text;
        assert_eq!(detected.dec.text, old.dec.text);
        assert!(!Rc::ptr_eq(&new, &detected));
    }

    #[test]
    fn a_new_document_does_not_reuse_layouts() {
        let mut app = App::new(HWND::default(), 96.0).unwrap();
        let bytes = vec![0xA4, 0xA4, 0xA4, 0xE5];
        let mut shown = vec![];
        for enc in [Enc::Gb18030, Enc::Big5] {
            let source = Source::from_bytes(bytes.clone(), enc);
            app.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
            let text = app.here().row(0).unwrap().text.dec.text.clone();
            assert_eq!(text, enc.decode(&bytes).text);
            assert_eq!(app.tab().view.units, text.len());
            shown.push(text);
        }
        assert_ne!(shown[0], shown[1]);
    }
}
