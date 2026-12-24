//! Input methods (IMM32) for text the program draws itself. A system edit control
//! needs none of this.
//!
//! Keep one [`Ime`] per window and give `message` every window message first. It says
//! whether it was one of the four input method messages it handles and, if so, what
//! happened to the composed text. Apply the events in order:
//!
//! - [`Event::Started`]: composing began; before any [`Event::Updated`].
//! - [`Event::Updated`]: show this text at the caret in place of the previous one.
//! - [`Event::Committed`]: drop the composed text, if any, and insert this.
//! - [`Event::Cancelled`]: drop the composed text.
//!
//! What the window has to do:
//!
//! - Pass every other message, other `WM_IME_*` included, to `DefWindowProc`. Keep
//!   handling `WM_CHAR` for what is typed without composing; results are not sent
//!   again that way.
//! - While composing, ignore keys reported as `VK_PROCESSKEY`.
//! - `commit` before acting on a shortcut or a click, and before its own `SetFocus`;
//!   `WM_KILLFOCUS` is too late.
//!
//! Secret fields: never compose in a password or the like, as the input method may
//! keep what was typed. `disable` input methods while such a field has the keyboard
//! and accept nothing if that fails. It applies to the whole window, so `enable` them
//! again when the keyboard leaves the field, and drop any composed text still shown.
//! It does not cover other ways in or out, such as the touch keyboard and its
//! predictions, handwriting, the clipboard or programs that watch the keyboard.
//!
//! When [`Finish::GivenUp`] comes back, the result may still arrive later, as a
//! [`Event::Committed`] that nothing tells apart. A caller about to show another
//! document should remember the old one and give it what is committed before the next
//! [`Event::Started`] or key press.
//!
//! `commit`, `cancel`, `disable`, `enable` and `place` can have messages sent to the
//! window during the call, so hold no borrow the window procedure needs. A result that
//! cannot be read (no context, or an IMM error) is lost: its message is consumed all
//! the same, and Windows does not send it again.
//!
//! `Ime` never holds text. It takes `&self`, so it may live outside whatever the
//! program borrows while handling messages, such as in a `thread_local!`.
//!
//! Not covered: reconversion, the Text Services Framework, layout and drawing of the
//! composed text, and clause boundaries (neighbouring clauses of one kind are one
//! segment). Buffers that held text are freed, not wiped.
use std::cell::Cell;
use std::fmt;
use std::ops::Range;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::Reply;

#[cfg(test)]
mod tests;

// Which parts of `WM_IME_COMPOSITION` there are; `win` checks them against Windows.
const GCS_COMPSTR: u32 = 0x0008;
const GCS_COMPATTR: u32 = 0x0010;
const GCS_CURSORPOS: u32 = 0x0080;
const GCS_RESULTSTR: u32 = 0x0800;

/// How far the input method has got with part of the composed text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum SegmentKind {
    /// Typed, not converted yet.
    Input,
    /// The part that candidates are being chosen for.
    Target,
    /// Converted.
    Converted,
}

/// Part of the composed text that is of one kind.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Segment {
    /// In UTF-16 units of [`Composition::text`].
    pub range: Range<usize>,
    /// Its kind.
    pub kind: SegmentKind,
}

/// The text being composed. `Debug` does not show it.
#[derive(Clone, PartialEq, Eq)]
pub struct Composition {
    /// UTF-16, never empty, with unpaired surrogates replaced by U+FFFD.
    pub text: Vec<u16>,
    /// Where the input method's cursor is, in units of `text`, at most its length and
    /// not inside a surrogate pair.
    pub cursor: usize,
    /// Cover `text` from start to end.
    pub segments: Vec<Segment>,
}

impl fmt::Debug for Composition {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Composition { text, cursor, segments } = self;
        f.debug_struct("Composition")
            .field("units", &text.len())
            .field("cursor", cursor)
            .field("segments", segments)
            .finish()
    }
}

/// What happened to the composed text. `Debug` does not show any text.
#[derive(Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Event {
    /// Composing began.
    Started,
    /// The composed text is now this.
    Updated(Composition),
    /// This text is final and to be inserted. Never empty.
    Committed(String),
    /// The composed text is gone and nothing is to be inserted.
    Cancelled,
}

impl fmt::Debug for Event {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Event::Started => f.write_str("Started"),
            Event::Updated(c) => f.debug_tuple("Updated").field(c).finish(),
            Event::Committed(_) => f.write_str("Committed(..)"),
            Event::Cancelled => f.write_str("Cancelled"),
        }
    }
}

/// How [`Ime::commit`] or [`Ime::cancel`] ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[must_use]
pub enum Finish {
    /// Nothing is being composed: the input method ended it with its events, or
    /// nothing was.
    Ended,
    /// The input method did not answer and the composition was given up. No event
    /// came: drop the composed text shown, without inserting it.
    GivenUp,
    /// Still composing: the input method has started a new composition.
    StillComposing,
}

/// The input method state of one window.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Ime {
    composing: Cell<bool>,
    /// Counts [`Event::Updated`], to see whether a call was answered with one.
    updates: Cell<u32>,
    /// The caret rectangle the input method was last told of.
    placed: Cell<Option<[i32; 4]>>,
}

impl Ime {
    /// Nothing is being composed.
    pub const fn new() -> Ime {
        Ime { composing: Cell::new(false), updates: Cell::new(0), placed: Cell::new(None) }
    }

    /// Whether something is being composed.
    pub fn composing(&self) -> bool {
        self.composing.get()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn start_message(&self) -> Option<Event> {
        (!self.composing.replace(true)).then(|| self.started())
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn end_message(&self) -> Option<Event> {
        self.composing.replace(false).then_some(Event::Cancelled)
    }

    fn started(&self) -> Event {
        // The input method is told of the caret again.
        self.placed.set(None);
        Event::Started
    }

    /// `ask` has the input method finish, which it does with messages during the call.
    /// Where it does not, as when its context is gone, the composition is given up, so
    /// that it cannot last for ever. A result that still comes later is committed as any.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn settle(&self, ask: impl FnOnce()) -> Finish {
        if !self.composing.get() {
            return Finish::Ended;
        }
        let updates = self.updates.get();
        ask();
        if !self.composing.get() {
            Finish::Ended
        } else if self.updates.get() != updates {
            // An update means there is a composition, a new one perhaps.
            Finish::StillComposing
        } else {
            self.composing.set(false);
            Finish::GivenUp
        }
    }

    /// One `WM_IME_COMPOSITION`. `get` is `ImmGetCompositionStringW` on the window's
    /// context: it fills the buffer, if there is one, and returns a length in bytes (or
    /// the cursor position), or a negative number on failure.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn composition(&self, flags: u32, mut get: impl FnMut(u32, Option<&mut [u8]>) -> i32) -> Vec<Event> {
        let mut on = self.composing.get();
        let mut events = vec![];
        // The result first: a new composition in the same message follows it.
        let result = flags & GCS_RESULTSTR != 0;
        if result {
            let text = units(&read(&mut get, GCS_RESULTSTR));
            if !text.is_empty() {
                events.push(Event::Committed(String::from_utf16_lossy(&text)));
                on = false;
            }
        }
        let comp = flags & GCS_COMPSTR != 0;
        // Only the attributes or the cursor changed.
        let moved = on && !comp && !result && flags & (GCS_COMPATTR | GCS_CURSORPOS) != 0;
        if comp || moved {
            let text = units(&read(&mut get, GCS_COMPSTR));
            if !text.is_empty() {
                // Also for an update that no start message came before.
                if !on {
                    events.push(self.started());
                }
                let attributes = read(&mut get, GCS_COMPATTR);
                let cursor = get(GCS_CURSORPOS, None).max(0) as usize & 0xFFFF;
                events.push(Event::Updated(compose(&text, &attributes, cursor)));
                self.updates.set(self.updates.get().wrapping_add(1));
                on = true;
            } else if comp {
                if on {
                    events.push(Event::Cancelled);
                }
                on = false;
            }
        } else if on && (flags == 0 || result) {
            events.push(Event::Cancelled);
            on = false;
        }
        self.composing.set(on);
        events
    }
}

/// Asks for the length, then for the content, and keeps as much as came.
fn read(get: &mut impl FnMut(u32, Option<&mut [u8]>) -> i32, what: u32) -> Vec<u8> {
    let mut bytes = vec![0; get(what, None).max(0) as usize];
    if !bytes.is_empty() {
        let got = get(what, Some(&mut bytes)).max(0) as usize;
        bytes.truncate(got);
    }
    bytes
}

fn units(bytes: &[u8]) -> Vec<u16> {
    bytes.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect()
}

fn is_low_surrogate(unit: u16) -> bool {
    (0xDC00..0xE000).contains(&unit)
}

/// `attributes` has one `ATTR_*` byte per unit; where it is short, the text is input.
fn compose(text: &[u16], attributes: &[u8], cursor: usize) -> Composition {
    let text: Vec<u16> = char::decode_utf16(text.iter().copied())
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect::<String>()
        .encode_utf16()
        .collect();
    let mut segments: Vec<Segment> = vec![];
    for (i, &unit) in text.iter().enumerate() {
        let kind = match attributes.get(i) {
            // ATTR_TARGET_CONVERTED, ATTR_TARGET_NOTCONVERTED
            Some(1 | 3) => SegmentKind::Target,
            // ATTR_CONVERTED, ATTR_FIXEDCONVERTED
            Some(2 | 5) => SegmentKind::Converted,
            _ => SegmentKind::Input,
        };
        match segments.last_mut() {
            // The second half of a pair goes with the first.
            Some(s) if s.kind == kind || is_low_surrogate(unit) => s.range.end = i + 1,
            _ => segments.push(Segment { range: i..i + 1, kind }),
        }
    }
    let mut cursor = cursor.min(text.len());
    if text.get(cursor).is_some_and(|&u| is_low_surrogate(u)) {
        cursor -= 1;
    }
    Composition { text, cursor, segments }
}
