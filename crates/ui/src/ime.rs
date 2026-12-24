//! Input methods (IMM32) for text the program draws itself. A system edit control
//! needs none of this.
//!
//! Keep one [`Ime`] per window and give `message` every window message. The result
//! tells whether it was an input method's and, if so, what happened to the composed
//! text. Apply the events in order:
//!
//! - [`Event::Started`]: composing began.
//! - [`Event::Updated`]: show this text at the caret in place of the previous one.
//! - [`Event::Committed`]: drop the composed text and insert this.
//! - [`Event::Cancelled`]: drop the composed text.
//!
//! Results are taken from `WM_IME_COMPOSITION` and the message is not passed on, so
//! Windows does not send them again as `WM_IME_CHAR` or `WM_CHAR`. Keep handling
//! `WM_CHAR` for what is typed without composing.
//!
//! `Ime` holds only whether something is being composed, never any text. It takes
//! `&self`, so it may live outside whatever the program borrows while handling
//! messages, such as in a `thread_local!`.
//!
//! Not covered: reconversion, the Text Services Framework, layout and drawing of the
//! composed text, clause boundaries (neighbouring clauses of one kind are one
//! segment), and a cursor move reported without the composed text. Buffers that held
//! text are freed, not wiped.
use std::cell::Cell;
use std::fmt;
use std::ops::Range;

#[cfg(windows)]
mod win;
#[cfg(windows)]
pub use win::{place, Reply};

#[cfg(test)]
mod tests;

// Which parts of `WM_IME_COMPOSITION` there are; `win` checks them against Windows.
const GCS_COMPSTR: u32 = 0x0008;
const GCS_COMPATTR: u32 = 0x0010;
const GCS_CURSORPOS: u32 = 0x0080;
const GCS_RESULTSTR: u32 = 0x0800;

/// How far the input method has got with part of the composed text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

/// The input method state of one window.
#[derive(Debug, Default)]
pub struct Ime {
    composing: Cell<bool>,
}

impl Ime {
    /// Nothing is being composed.
    pub const fn new() -> Ime {
        Ime { composing: Cell::new(false) }
    }

    /// Whether something is being composed.
    pub fn composing(&self) -> bool {
        self.composing.get()
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn start(&self) -> Option<Event> {
        (!self.composing.replace(true)).then_some(Event::Started)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn ended(&self) -> Option<Event> {
        self.composing.replace(false).then_some(Event::Cancelled)
    }

    /// One `WM_IME_COMPOSITION`. `get` is `ImmGetCompositionStringW` on the window's
    /// context: it fills the buffer, if there is one, and returns a length in bytes (or
    /// the cursor position), or a negative number on failure.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn composition(&self, flags: u32, mut get: impl FnMut(u32, Option<&mut [u8]>) -> i32) -> Vec<Event> {
        let was = self.composing.get();
        let mut on = was;
        let mut events = vec![];
        // The result first: a new composition in the same message follows it.
        if flags & GCS_RESULTSTR != 0 {
            let text = units(&read(&mut get, GCS_RESULTSTR));
            if !text.is_empty() {
                events.push(Event::Committed(String::from_utf16_lossy(&text)));
                on = false;
            }
        }
        if flags & GCS_COMPSTR != 0 {
            let text = units(&read(&mut get, GCS_COMPSTR));
            if text.is_empty() {
                if on {
                    events.push(Event::Cancelled);
                }
                on = false;
            } else {
                // Also for an update that no start message came before.
                if !was {
                    events.push(Event::Started);
                }
                let attributes = read(&mut get, GCS_COMPATTR);
                let cursor = get(GCS_CURSORPOS, None).max(0) as usize & 0xFFFF;
                events.push(Event::Updated(compose(&text, &attributes, cursor)));
                on = true;
            }
        } else if on && (flags == 0 || flags & GCS_RESULTSTR != 0) {
            events.push(Event::Cancelled);
            on = false;
        }
        self.composing.set(on);
        events
    }
}

/// Asks for the length, then for the content, which may have changed in between.
fn read(get: &mut impl FnMut(u32, Option<&mut [u8]>) -> i32, what: u32) -> Vec<u8> {
    for _ in 0..3 {
        let need = get(what, None);
        if need <= 0 {
            break;
        }
        let mut bytes = vec![0; need as usize];
        let got = get(what, Some(&mut bytes));
        // If it has grown, only a part of it is here.
        if get(what, None) <= need {
            bytes.truncate(got.max(0) as usize);
            return bytes;
        }
    }
    vec![]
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
