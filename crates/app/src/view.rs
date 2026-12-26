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
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

pub const UI: Access = Access::Cached;
pub const STATUS_H: f32 = 26.0;
pub const FIND_H: f32 = 38.0;
pub const PAD: f32 = 8.0;
/// Rows kept laid out, in number and in UTF-16 units.
const TEXT_ROWS: usize = 1500;
const TEXT_UNITS: usize = 400_000;

pub struct Text {
    pub dec: Decoded,
    pub line: gfx::Line,
}
#[derive(Clone)]
pub struct Row {
    pub start: u64,
    /// Content without a byte order mark and without the line ending.
    pub from: u64,
    pub to: u64,
    pub next: Option<u64>,
    pub text: Rc<Text>,
}
impl Row {
    pub fn x(&self, off: u64) -> f32 {
        self.text.line.x_of(self.unit(off))
    }
    pub fn unit(&self, off: u64) -> usize {
        self.text.dec.unit_at(off.clamp(self.from, self.to) as usize - self.from as usize)
    }
    pub fn offset(&self, unit: usize) -> u64 {
        self.from + self.text.dec.offsets[unit.min(self.text.dec.text.len())] as u64
    }
    pub fn at_x(&self, x: f32) -> u64 {
        let o = self.offset(self.text.line.unit_at(x));
        // The end of a cut row is drawn on the next row, so stay before it.
        if self.next == Some(o) && o > self.from { self.offset(self.text.dec.text.len() - 1) } else { o }
    }
}

pub struct View {
    pub top: u64,
    pub x: f32,
    pub caret: u64,
    pub anchor: u64,
    pub goal_x: Option<f32>,
    pub reveal: bool,
    pub queue: VecDeque<Cmd>,
    /// Laid out rows by their exact bytes, with the frame that last used them.
    texts: HashMap<Vec<u8>, (u64, Rc<Text>)>,
    /// UTF-16 units of all rows in `texts`.
    units: usize,
    pub frame: u64,
    pub read_warning: crate::diagnostics::ReadWarning,
    /// The rows on screen: where each starts, and its y.
    pub rows: Vec<(u64, f32)>,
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
            queue: VecDeque::new(),
            texts: HashMap::new(),
            units: 0,
            frame: 0,
            read_warning: Default::default(),
            rows: vec![],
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
        self.queue.clear();
        self.goal_x = None;
        self.reveal = false;
        self.comp = None;
    }
    pub fn forget_texts(&mut self) {
        self.texts.clear();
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
        self.texts = HashMap::new();
        self.units = 0;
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
            return Some(Row { start, from, to, next, text: t.clone() });
        }
        let dec = e.decode(&b);
        // Control characters get visible stand-ins of the same length.
        let text = Rc::new(Text { line: self.gfx.line(text::shown(&dec.text))?, dec });
        let n = text.dec.text.len();
        if v.texts.len() > TEXT_ROWS || v.units + n > TEXT_UNITS {
            let (old, units) = (v.frame.saturating_sub(2), &mut v.units);
            v.texts.retain(|_, v| {
                let keep = v.0 >= old;
                if !keep {
                    *units -= v.1.dec.text.len();
                }
                keep
            });
        }
        v.units += n;
        v.texts.insert(b, (v.frame, text.clone()));
        Some(Row { start, from, to, next, text })
    }

    /// Whether the last row already fits on screen.
    pub fn shows_end(&self) -> Option<bool> {
        let mut at = self.view.top;
        for _ in 0..self.visible() {
            match self.snap().next_row(at, UI)? {
                Some(n) => at = n,
                None => return Some(true),
            }
        }
        Some(false)
    }

    /// Scrolls so the caret can be seen. `None` while its page is being read.
    pub fn show_caret(&mut self) -> Option<()> {
        let row = self.snap().row_start(self.view.caret, UI)?;
        let n = self.visible().max(1);
        if row < self.view.top {
            let near = (0..3).try_fold(row, |at, _| self.snap().next_row(at, UI)?.or(Some(at)))? >= self.view.top;
            self.view.top = self.up(row, if near { 0 } else { n / 2 })?;
        } else {
            let (mut at, mut i) = (self.view.top, 0);
            while at < row && i < n + 3 {
                match self.snap().next_row(at, UI)? {
                    Some(t) => at = t,
                    None => break,
                }
                i += 1;
            }
            if at != row {
                self.view.top = self.up(row, n / 2)?;
                if self.view.top > 0 && self.shows_end()? {
                    // Near the end, fill the screen instead of centering.
                    let last = self.snap().row_start(self.snap().len(), UI)?;
                    self.view.top = self.up(last, n - 1)?;
                }
            } else if i >= n {
                self.view.top = self.up(row, n - 1)?;
            }
        }
        let x = self.row(row)?.x(self.view.caret);
        let w = self.dip(self.size.0) - self.view.gutter - 2.0 * PAD;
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
    pub fn hit(&self, px: i32, py: i32) -> Option<(u64, f32)> {
        let (x, y) = (px as f32 * 96.0 / self.dpi, py as f32 * 96.0 / self.dpi);
        let i = self.view.rows.partition_point(|r| r.1 <= y).max(1) - 1;
        Some((self.view.rows.get(i)?.0, x - self.view.gutter - PAD + self.view.x))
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
