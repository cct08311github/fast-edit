//! The row of tabs. Text is measured on changes to the names, tabs or width,
//! or when retrying a failed label. Marks and states are captured per frame.
use crate::gfx::{self, rgb, Canvas, Gfx};
use crate::tab::{State, Tab};
use crate::text::plain;
use fastedit_core::drag::Drag;
use fastedit_core::tabs::{zone, Mark};
use fastedit_core::tabstrip::{self, Gap, Place, Press};
use fastedit_core::theme::LIGHT as COLOR;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use windows::Win32::Graphics::DirectWrite::IDWriteTextLayout;

pub const ROW: f32 = 28.0;
const PAD: f32 = 8.0;
/// Room for the unsaved dot, and before it for the lock or warning.
const SLOT: f32 = 12.0;
const CLOSE: f32 = 20.0;
/// Everything in a tab that is not the name.
const AROUND: f32 = PAD + 4.0 + 2.0 * SLOT + CLOSE + 4.0;
const NARROWEST: f32 = 64.0;
const WIDEST: f32 = 240.0;
/// Kept free at the right for the mark that says there are more rows.
const MORE: f32 = 8.0;
/// This near an edge, a dragged tab scrolls the tabs.
const EDGE: f32 = 8.0;
/// The button at the end of a single row that lists all tabs.
pub const LIST: f32 = 24.0;
/// How far a step of the wheel or a drag takes a single row.
const STEP: f32 = 64.0;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Tab(u64),
    Close(u64),
    /// The list of all tabs.
    List,
    Blank,
}
impl Hit {
    pub fn tab(self) -> Option<u64> {
        match self {
            Hit::Tab(t) | Hit::Close(t) => Some(t),
            Hit::List | Hit::Blank => None,
        }
    }
}

struct Item {
    id: u64,
    place: Place,
    /// `None` if the name could not be laid out; the tab keeps its place all the same.
    text: Option<IDWriteTextLayout>,
}

/// Layout version covers names, order, width and positions. Keep only
/// the other drawing inputs, never a second set of names or layouts.
#[derive(PartialEq)]
pub(crate) struct Frame {
    version: u64,
    first: usize,
    offset: f32,
    shown: usize,
    single: bool,
    active: usize,
    focused: bool,
    hover: Option<Hit>,
    held: Option<Hit>,
    marker: Option<(f32, f32)>,
    badges: Vec<Badges>,
}

#[derive(PartialEq)]
struct Badges {
    mark: Mark,
    dirty: bool,
    warning: bool,
    locked: bool,
}

/// The full path of the tab the pointer rests on.
struct Tip {
    text: String,
    room: f32,
    layout: IDWriteTextLayout,
    size: (f32, f32),
}

#[cfg(test)]
thread_local! {
    /// Stands in for a name DirectWrite cannot lay out.
    static UNLAID: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn locked(tab: &Tab) -> bool {
    tab.buf.read_only || tab.buf.locked || matches!(tab.buf.state, State::ReadOnly | State::Incomplete)
}

fn lay(gfx: &Gfx, label: &str) -> Option<IDWriteTextLayout> {
    #[cfg(test)]
    if UNLAID.with_borrow(|u| u.as_deref() == Some(label)) {
        return None;
    }
    gfx.ui_layout(label)
}

#[derive(Default)]
pub struct Strip {
    /// In the order of the tabs.
    items: Vec<Item>,
    width: f32,
    /// What the items were laid out from.
    names: Vec<(u64, Option<PathBuf>, u32, Option<&'static str>)>,
    /// Laid out labels by name and folder.
    cache: HashMap<(String, Option<String>), (IDWriteTextLayout, f32)>,
    /// A missing label is retried on a later frame, at most once per second
    /// while the tabs and their geometry stay unchanged.
    retry_after: Option<Instant>,
    first: usize,
    /// All tabs in one row that scrolls sideways, instead of as many as it takes.
    pub single: bool,
    /// How far that row is scrolled.
    offset: f32,
    /// Rows the window has room for.
    most: usize,
    /// Counts layouts, and with it the tab last scrolled to.
    version: u64,
    revealed: (u64, u64, usize),
    pub hover: Option<Hit>,
    pub pressed: Press<Hit>,
    /// The tab the middle button went down on.
    pub middle: Press<u64>,
    pub tip_for: Option<u64>,
    tip: Option<Tip>,
    /// What is left of a part step of the wheel.
    pub wheel: i32,
    pub drag: Drag,
    /// Where the dragged tab would go if let go now.
    drop: Option<Gap>,
    /// Which way the pointer of a drag asks the rows to scroll.
    pub edge: i64,
    #[cfg(feature = "bench")]
    pub layouts_made: u64,
}

impl Strip {
    /// In DIPs. One row before the first layout.
    pub fn height(&self) -> f32 {
        self.rows().clamp(1, self.shown()) as f32 * ROW
    }
    fn shown(&self) -> usize {
        self.most.max(1)
    }
    fn rows(&self) -> usize {
        self.items.last().map_or(0, |i| i.place.row + 1)
    }

    pub fn set_single(&mut self, single: bool) {
        (self.single, self.first, self.offset) = (single, 0, 0.0);
        // Everything is placed anew.
        self.names.clear();
    }
    /// The width the tabs of a single row show in.
    fn view(&self) -> f32 {
        (self.width - LIST).max(1.0)
    }
    /// The length of a single row.
    fn total(&self) -> f32 {
        self.items.last().map_or(0.0, |i| i.place.x + i.place.width)
    }

    /// The next layout brings the tab on screen into sight, scrolled away or not.
    pub fn reveal_again(&mut self) {
        // No tab has the number 0.
        self.revealed.0 = 0;
    }

    /// Lays out again if anything that decides places has changed, and keeps the tab on
    /// screen in sight when it or the layout changes. Scrolling by wheel is left alone.
    pub fn update(&mut self, tabs: &[Tab], active: usize, width: f32, most: usize, gfx: &Gfx) {
        self.most = most;
        let same = self.width == width
            && self.names.len() == tabs.len()
            && self.names.iter().zip(tabs).all(|(n, t)| n.0 == t.id && n.1.as_ref() == t.file() && n.2 == t.buf.untitled && n.3 == t.buf.fixed);
        if !same || self.retry_after.is_some_and(|at| Instant::now() >= at) {
            let previous = self.version;
            let visible = |strip: &Strip| {
                let (x, _, w) = strip.rect_of(tabs.get(active)?.id)?;
                Some(!strip.single || (x >= 0.0 && x + w <= strip.view()))
            };
            let before = visible(self);
            self.relayout(tabs, width, gfx);
            // Retry without scrolling a manually hidden tab back into view.
            // Reveal it if the new widths would hide a previously visible tab.
            if same && self.revealed.1 == previous && visible(self) >= before {
                self.revealed.1 = self.version;
            }
        }
        self.first = tabstrip::clamp_scroll(self.first, self.rows(), self.shown());
        self.offset = tabstrip::clamp_offset(self.offset, self.total(), self.view());
        let Some(tab) = tabs.get(active) else {
            self.reveal_again();
            return;
        };
        let shown = (tab.id, self.version, self.most);
        if self.revealed != shown {
            self.revealed = shown;
            if let Some(i) = self.items.get(active) {
                self.first = tabstrip::reveal(self.first, i.place.row, self.rows(), self.shown());
                if self.single {
                    self.offset = tabstrip::reveal_offset(self.offset, i.place.x, i.place.width, self.total(), self.view());
                }
            }
        }
    }

    fn relayout(&mut self, tabs: &[Tab], width: f32, gfx: &Gfx) {
        self.width = width;
        self.version += 1;
        self.names = tabs.iter().map(|t| (t.id, t.file().cloned(), t.buf.untitled, t.buf.fixed)).collect();
        #[cfg(feature = "bench")]
        {
            self.layouts_made += 1;
        }
        let paths: Vec<Option<String>> = tabs.iter().map(|t| t.file().map(|p| p.to_string_lossy().into_owned())).collect();
        let folders = tabstrip::folders(&paths.iter().map(Option::as_deref).collect::<Vec<_>>());
        if self.cache.len() > 2 * tabs.len() + 64 {
            self.cache.clear();
        }
        let mut texts = vec![];
        let mut missing = false;
        for (t, folder) in tabs.iter().zip(folders) {
            let key = (t.name(), folder.map(|f| plain(&f)));
            let (layout, w) = if let Some((layout, w)) = self.cache.get(&key) {
                (Some(layout.clone()), *w)
            } else {
                let estimated = std::cell::Cell::new(false);
                let measure = |s: &str| match lay(gfx, s) {
                    Some(layout) => gfx::width(&layout),
                    None => {
                        estimated.set(true);
                        8.0 * s.chars().count() as f32
                    }
                };
                let label = tabstrip::label(&key.0, key.1.as_deref(), WIDEST - AROUND, &measure);
                let layout = lay(gfx, &label);
                let w = layout.as_ref().map_or(0.0, gfx::width);
                // An estimated width can change the ellipsis even if the
                // final label drew correctly. Use it for this frame only.
                if estimated.get() {
                    missing = true;
                } else if let Some(l) = layout.as_ref() {
                    self.cache.insert(key, (l.clone(), w));
                }
                (layout, w)
            };
            // One entry for every tab: drawing and hitting go by position.
            missing |= layout.is_none();
            let wide = (((w + AROUND) / 4.0).ceil() * 4.0).clamp(NARROWEST, WIDEST);
            texts.push((t.id, layout, wide));
        }
        let widths: Vec<f32> = texts.iter().map(|t| t.2).collect();
        let places = tabstrip::layout(&widths, if self.single { f32::MAX } else { width - MORE });
        self.items = texts.into_iter().zip(places).map(|((id, text, _), place)| Item { id, place, text }).collect();
        self.retry_after = missing.then(|| Instant::now() + Duration::from_secs(1));
    }

    /// Brings a drag up to date with the tabs and the layout as they now are. `scale`
    /// turns its pixels into DIPs.
    pub fn follow(&mut self, tabs: &[Tab], scale: f32) {
        self.drag.check(|id| tabs.iter().any(|t| t.id == id));
        (self.drop, self.edge) = (None, 0);
        let Some((id, at)) = self.drag.dragging() else { return };
        let Some(tab) = tabs.iter().find(|t| t.id == id) else { return };
        let (x, y) = (at.0 as f32 * scale, at.1 as f32 * scale);
        let height = self.height();
        // A little below the tabs still counts, so that the edge there can be reached.
        if x < 0.0 || x >= self.width || y < 0.0 || y >= height + EDGE {
            return;
        }
        // A single row scrolls at its ends, several rows at the top and bottom.
        let (way, back, on) = if self.single {
            (tabstrip::edge(x, self.view(), 3.0 * EDGE), self.offset > 0.0, self.offset < self.total() - self.view())
        } else {
            (tabstrip::edge(y, height, EDGE), self.first > 0, self.first + self.shown() < self.rows())
        };
        self.edge = if (way < 0 && back) || (way > 0 && on) { way } else { 0 };
        let x = if self.single { x.min(self.view()) + self.offset } else { x };
        let places: Vec<Place> = self.items.iter().map(|i| i.place).collect();
        let pinned = tabs.iter().filter(|t| t.mark.pinned).count();
        let row = self.first + (y.min(height - 1.0) / ROW) as usize;
        self.drop = Some(tabstrip::gap(&places, row, x, zone(tab.mark.pinned, pinned, places.len())));
    }
    /// The button was let go: the tab and the gap to put it in, if it was dragged to one.
    pub fn take_drop(&mut self) -> Option<(u64, usize)> {
        let gap = self.drop.take();
        self.edge = 0;
        Some(self.drag.release()?).zip(gap.map(|g| g.index))
    }
    /// Whether a dragged tab has somewhere to go.
    pub fn has_drop(&self) -> bool {
        self.drop.is_some()
    }

    /// A resize during a drag can leave less room than the two margins.
    /// Centre the marker then, without moving the drop itself.
    fn drop_marker(&self) -> Option<(f32, f32)> {
        let gap = self.drop?;
        let row = gap.row.checked_sub(self.first).filter(|&r| r < self.shown())?;
        let width = if self.single { self.view() } else { self.width.max(1.0) };
        let margin = (width * 0.5).min(2.0);
        Some(((gap.x - self.offset).clamp(margin, width - margin), row as f32 * ROW))
    }
    /// Gives a drag up. True if a tab was being dragged.
    pub fn cancel_drag(&mut self) -> bool {
        (self.drop, self.edge) = (None, 0);
        self.drag.cancel()
    }

    /// Scrolls the rows themselves.
    pub fn scroll(&mut self, by: i64) {
        if self.single {
            self.offset = tabstrip::clamp_offset(self.offset + by as f32 * STEP, self.total(), self.view());
        }
        let first = (self.first as i64).saturating_add(by).clamp(0, isize::MAX as i64);
        self.first = tabstrip::clamp_scroll(first as usize, self.rows(), self.shown());
    }

    /// Include labels outside the current viewport, which are reachable by scrolling.
    #[cfg(any(test, feature = "bench"))]
    pub fn all_laid_out(&self, tabs: &[Tab]) -> bool {
        self.retry_after.is_none() && self.items.len() == tabs.len() && self.items.iter().zip(tabs).all(|(item, t)| item.id == t.id && item.text.is_some())
    }

    /// Where a tab is on screen: x, y and width.
    pub fn rect_of(&self, tab: u64) -> Option<(f32, f32, f32)> {
        let p = self.items.iter().find(|i| i.id == tab)?.place;
        let row = p.row.checked_sub(self.first).filter(|&r| r < self.shown())?;
        let x = p.x - self.offset;
        if self.single && (x + p.width <= 0.0 || x >= self.view()) {
            return None;
        }
        Some((x, row as f32 * ROW, p.width))
    }

    /// What is at a point in DIPs; `None` below or beside the row of tabs.
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        if x < 0.0 || y < 0.0 || y >= self.height() || x >= self.width {
            return None;
        }
        if self.single && x >= self.view() {
            return Some(Hit::List);
        }
        let x = x + self.offset;
        let row = self.first + (y / ROW) as usize;
        let Some(i) = self.items.iter().find(|i| i.place.row == row && x >= i.place.x && x < i.place.x + i.place.width) else {
            return Some(Hit::Blank);
        };
        let right = i.place.x + i.place.width - 4.0;
        let close = x >= right - CLOSE && x < right && (4.0..4.0 + CLOSE).contains(&(y % ROW));
        Some(if close { Hit::Close(i.id) } else { Hit::Tab(i.id) })
    }

    /// Lays out the tip, if one is due and it has changed.
    pub fn update_tip(&mut self, tabs: &[Tab], gfx: &Gfx) {
        let Some(t) = self.tip_for.and_then(|id| tabs.iter().find(|t| t.id == id)) else {
            self.tip = None;
            return;
        };
        let mut text = t.full_name();
        if let Some(e) = t.buf.external {
            text = format!("{text}\n{e}");
        }
        if locked(t) {
            text += "\n唯讀";
        }
        let room = (self.width - 24.0).clamp(80.0, 640.0);
        if self.tip.as_ref().is_some_and(|tip| tip.text == text && tip.room == room) {
            return;
        }
        self.tip = gfx.wrapped(&text, room).map(|(layout, size)| Tip { text, room, layout, size });
    }

    pub(crate) fn frame(&self, tabs: &[Tab], active: usize, focused: bool) -> Frame {
        Frame {
            version: self.version,
            first: self.first,
            offset: self.offset,
            shown: self.shown(),
            single: self.single,
            active,
            focused,
            hover: self.hover,
            held: self.pressed.held(),
            marker: self.drop_marker(),
            badges: tabs.iter().map(|tab| Badges {
                mark: tab.mark,
                dirty: tab.buf.doc.dirty(),
                warning: tab.buf.external.is_some(),
                locked: locked(tab),
            }).collect(),
        }
    }

    pub(crate) fn draw(&self, c: &Canvas, frame: &Frame) {
        let (width, height) = (self.width.max(1.0), self.height());
        c.rect(0.0, 0.0, width + MORE, height, rgb(COLOR.strip));
        c.rect(0.0, height - 1.0, width + MORE, 1.0, rgb(COLOR.border));
        let view = if self.single { self.view() } else { width + MORE };
        c.clip(0.0, 0.0, view, height, || self.draw_tabs(c, frame));
        if self.single {
            self.draw_list_button(c, frame.hover == Some(Hit::List));
        }
        if let Some((x, y)) = frame.marker {
            // A line between the two tabs, with a head at each end.
            let color = rgb(COLOR.ink);
            c.rect(x - 1.0, y, 2.0, ROW, color);
            c.rect(x - 4.0, y, 8.0, 3.0, color);
            c.rect(x - 4.0, y + ROW - 3.0, 8.0, 3.0, color);
        }
        // Where the view is among what there is.
        let rows = self.rows();
        if rows > self.shown() {
            let each = height / rows as f32;
            c.rect(width - 6.0, self.first as f32 * each, 4.0, self.shown() as f32 * each, rgb(COLOR.mark));
        }
        if self.single && self.total() > view {
            let each = view / self.total();
            c.rect(self.offset * each, height - 2.0, view * each, 2.0, rgb(COLOR.mark));
        }
    }

    fn draw_list_button(&self, c: &Canvas, over: bool) {
        let x = self.view();
        c.rect(x, 0.0, LIST, ROW - 1.0, rgb(if over { COLOR.tab_hover } else { COLOR.tab }));
        c.rect(x, 0.0, 1.0, ROW, rgb(COLOR.border));
        // A triangle pointing down.
        for k in 0..5 {
            let k = k as f32;
            c.rect(x + LIST / 2.0 - 5.0 + k, ROW / 2.0 - 2.0 + k, 10.0 - 2.0 * k, 1.0, rgb(COLOR.mark));
        }
    }

    fn draw_tabs(&self, c: &Canvas, frame: &Frame) {
        for (i, (item, tab)) in self.items.iter().zip(&frame.badges).enumerate() {
            let Some(row) = item.place.row.checked_sub(self.first).filter(|&r| r < self.shown()) else { continue };
            let (x, y, w) = (item.place.x - self.offset, row as f32 * ROW, item.place.width);
            if self.single && (x + w <= 0.0 || x >= self.view()) {
                continue;
            }
            let shown = i == frame.active;
            let over = frame.hover.and_then(Hit::tab) == Some(item.id);
            let held = frame.held == Some(Hit::Tab(item.id));
            let back = match () {
                _ if shown => COLOR.tab_shown,
                _ if held => COLOR.tab_pressed,
                _ if over => COLOR.tab_hover,
                _ => COLOR.tab,
            };
            c.rect(x, y, w, ROW, rgb(back));
            c.rect(x + w - 1.0, y, 1.0, ROW, rgb(COLOR.border));
            if shown {
                c.rect(x, y, w, 4.0, rgb(if frame.focused { COLOR.accent } else { COLOR.accent_idle }));
            } else {
                c.rect(x, y + ROW - 1.0, w, 1.0, rgb(COLOR.border));
            }
            let ink = rgb(if shown { COLOR.tab_ink_shown } else { COLOR.tab_ink });
            if let Some(text) = &item.text {
                c.clip(x + PAD, y, w - AROUND, ROW, || c.layout(x + PAD, y, text, ink));
            }
            let right = x + w - 4.0 - CLOSE;
            let (mx, my) = (right - 2.0 * SLOT + 2.0, y + 10.0);
            if tab.warning {
                // A warning triangle.
                let color = rgb(COLOR.alert);
                c.stroke((mx + 4.0, my), (mx + 8.5, my + 8.0), color, 1.2);
                c.stroke((mx + 8.5, my + 8.0), (mx - 0.5, my + 8.0), color, 1.2);
                c.stroke((mx - 0.5, my + 8.0), (mx + 4.0, my), color, 1.2);
                c.stroke((mx + 4.0, my + 3.0), (mx + 4.0, my + 5.5), color, 1.2);
            } else if tab.locked {
                // A padlock: shackle, then body.
                let color = rgb(COLOR.mark);
                c.stroke((mx + 2.0, my + 4.0), (mx + 2.0, my), color, 1.2);
                c.stroke((mx + 2.0, my), (mx + 6.0, my), color, 1.2);
                c.stroke((mx + 6.0, my), (mx + 6.0, my + 4.0), color, 1.2);
                c.rect(mx, my + 3.5, 8.0, 5.5, color);
            }
            if tab.dirty {
                c.dot(right - SLOT / 2.0, y + ROW / 2.0, 3.5, rgb(COLOR.unsaved));
            }
            if tab.mark.color != 0 {
                // Along the bottom and short of the sides; the tab on screen is told by
                // its white ground and the bar along the top.
                let color = COLOR.tag[(tab.mark.color - 1) as usize % COLOR.tag.len()];
                c.rect(x + 4.0, y + ROW - 5.0, w - 8.0, 3.0, rgb(color));
            }
            if shown || over || tab.mark.pinned {
                let close = Hit::Close(item.id);
                if frame.hover == Some(close) {
                    let held = frame.held == Some(close);
                    c.rect(right, y + 4.0, CLOSE, CLOSE, rgb(if held { COLOR.close_pressed } else { COLOR.close_hover }));
                }
                let (cx, cy, r) = (right + CLOSE / 2.0, y + ROW / 2.0, 4.0);
                if tab.mark.pinned {
                    // A pin: head, collar and point.
                    let color = rgb(COLOR.mark);
                    c.dot(cx, cy - 3.5, 3.0, color);
                    c.rect(cx - 4.5, cy - 1.0, 9.0, 1.8, color);
                    c.stroke((cx, cy), (cx, cy + 6.0), color, 1.4);
                } else {
                    c.stroke((cx - r, cy - r), (cx + r, cy + r), rgb(COLOR.mark), 1.4);
                    c.stroke((cx - r, cy + r), (cx + r, cy - r), rgb(COLOR.mark), 1.4);
                }
            }
        }
    }

    fn tip_rect(&self) -> Option<(f32, f32, f32, f32)> {
        let tip = self.tip.as_ref()?;
        let (x, y, _) = self.rect_of(self.tip_for?)?;
        // A resized window can be narrower than the minimum text layout.
        let w = (tip.size.0 + 16.0).min(self.width);
        let margin = ((self.width - w) / 2.0).min(4.0);
        let x = x.min(self.width - w - margin).max(margin);
        (w > 0.0).then_some((x, y + ROW + 4.0, w, tip.size.1 + 8.0))
    }

    /// Drawn after everything else, as it lies over the text.
    pub fn draw_tip(&self, c: &Canvas) {
        let (Some(tip), Some((x, y, w, h))) = (&self.tip, self.tip_rect()) else { return };
        c.rect(x, y, w, h, rgb(COLOR.tip));
        c.clip(x, y, w, h, || c.layout(x + 8.0, y + 4.0, &tip.layout, rgb(COLOR.tip_ink)));
    }
}

#[cfg(test)]
mod tests;
