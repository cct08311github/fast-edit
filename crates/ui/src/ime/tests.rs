use super::*;
use Event::{Cancelled, Committed, Started};
use SegmentKind::{Converted, Input, Target};

const RESULT: u32 = GCS_RESULTSTR;
const COMP: u32 = GCS_COMPSTR;

/// What a context holds at one message.
#[derive(Default)]
struct Held {
    result: Vec<u16>,
    comp: Vec<u16>,
    attributes: Vec<u8>,
    cursor: i32,
}

impl Held {
    fn get(&self, what: u32, buffer: Option<&mut [u8]>) -> i32 {
        let wide = |t: &[u16]| t.iter().flat_map(|u| u.to_le_bytes()).collect();
        let bytes: Vec<u8> = match what {
            GCS_RESULTSTR => wide(&self.result),
            GCS_COMPSTR => wide(&self.comp),
            GCS_COMPATTR => self.attributes.clone(),
            GCS_CURSORPOS => return self.cursor,
            _ => return -1,
        };
        if let Some(b) = buffer {
            let n = b.len().min(bytes.len());
            b[..n].copy_from_slice(&bytes[..n]);
        }
        bytes.len() as i32
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn send(ime: &Ime, flags: u32, result: &str, comp: &str) -> Vec<Event> {
    let held = Held { result: wide(result), comp: wide(comp), cursor: 9, ..Held::default() };
    ime.composition(flags, |what, b| held.get(what, b))
}

/// The update `send` makes of `comp`.
fn updated(comp: &str) -> Event {
    let text = wide(comp);
    let segments = vec![Segment { range: 0..text.len(), kind: Input }];
    Event::Updated(Composition { cursor: text.len(), text, segments })
}

fn committed(s: &str) -> Event {
    Committed(s.into())
}

enum Step {
    Start,
    Comp(u32, &'static str, &'static str),
    End,
}

#[test]
fn message_orders() {
    use Step::{Comp, End, Start};
    let c = |comp| Comp(COMP, "", comp);
    let r = |result| Comp(RESULT, result, "");
    type Table = Vec<(&'static str, Vec<(Step, Vec<Event>)>)>;
    let table: Table = vec![
        ("ordinary commit", vec![
            (Start, vec![Started]),
            (c("ㄓ"), vec![updated("ㄓ")]),
            (c("中"), vec![updated("中")]),
            (r("中"), vec![committed("中")]),
            (End, vec![]),
        ]),
        ("cancel by an empty composition", vec![
            (Start, vec![Started]),
            (c("a"), vec![updated("a")]),
            (c(""), vec![Cancelled]),
            (End, vec![]),
        ]),
        ("cancel by no flags", vec![
            (Start, vec![Started]),
            (c("a"), vec![updated("a")]),
            (Comp(0, "", ""), vec![Cancelled]),
            (End, vec![]),
        ]),
        ("cancel by the end alone, as when the input method is switched", vec![
            (Start, vec![Started]),
            (c("a"), vec![updated("a")]),
            (End, vec![Cancelled]),
            (End, vec![]),
        ]),
        ("start and end with nothing between", vec![(Start, vec![Started]), (End, vec![Cancelled])]),
        ("start twice", vec![(Start, vec![Started]), (Start, vec![])]),
        ("commit and a new composition in one message", vec![
            (Start, vec![Started]),
            (c("zhongwen"), vec![updated("zhongwen")]),
            (Comp(RESULT | COMP, "中", "wen"), vec![committed("中"), updated("wen")]),
            (r("文"), vec![committed("文")]),
            (End, vec![]),
        ]),
        ("both at once without a start", vec![(
            Comp(RESULT | COMP, "中", "w"),
            vec![committed("中"), Started, updated("w")],
        )]),
        ("commit with an empty new composition", vec![
            (Start, vec![Started]),
            (Comp(RESULT | COMP, "中", ""), vec![committed("中")]),
            (End, vec![]),
        ]),
        ("update without a start", vec![(c("a"), vec![Started, updated("a")]), (c("ab"), vec![updated("ab")])]),
        ("update after the end", vec![
            (Start, vec![Started]),
            (End, vec![Cancelled]),
            (c("a"), vec![Started, updated("a")]),
        ]),
        ("result with no composition, such as punctuation", vec![(r("，"), vec![committed("，")]), (End, vec![])]),
        ("end before the result", vec![
            (Start, vec![Started]),
            (c("a"), vec![updated("a")]),
            (End, vec![Cancelled]),
            (r("啊"), vec![committed("啊")]),
        ]),
        ("empty result", vec![(Start, vec![Started]), (r(""), vec![Cancelled]), (End, vec![])]),
        ("cursor alone leaves all as it is", vec![
            (c("a"), vec![Started, updated("a")]),
            (Comp(GCS_CURSORPOS, "", ""), vec![]),
        ]),
        ("nothing to cancel", vec![(Comp(0, "", ""), vec![]), (c(""), vec![]), (End, vec![])]),
    ];
    for (name, steps) in table {
        let ime = Ime::new();
        for (i, (step, expected)) in steps.into_iter().enumerate() {
            let got: Vec<Event> = match step {
                Start => ime.start().into_iter().collect(),
                Comp(flags, result, comp) => send(&ime, flags, result, comp),
                End => ime.ended().into_iter().collect(),
            };
            // `Debug` hides the text, so say where.
            assert!(got == expected, "{name}, step {i}: {got:?}");
            let last_is_over = matches!(got.last(), Some(Cancelled | Committed(_)));
            assert!(!(last_is_over && ime.composing()), "{name}, step {i}");
        }
    }
}

fn update_of(held: Held) -> Composition {
    match Ime::new().composition(COMP, |what, b| held.get(what, b)).pop() {
        Some(Event::Updated(c)) => c,
        other => panic!("{other:?}"),
    }
}

fn kinds(c: &Composition) -> Vec<(Range<usize>, SegmentKind)> {
    c.segments.iter().map(|s| (s.range.clone(), s.kind)).collect()
}

#[test]
fn attributes_become_segments() {
    let c = update_of(Held { comp: wide("abcdefg"), attributes: vec![0, 4, 2, 5, 1, 3, 99], ..Held::default() });
    assert_eq!(kinds(&c), [(0..2, Input), (2..4, Converted), (4..6, Target), (6..7, Input)]);
    // Fewer and more attributes than units.
    let c = update_of(Held { comp: wide("abc"), attributes: vec![1], ..Held::default() });
    assert_eq!(kinds(&c), [(0..1, Target), (1..3, Input)]);
    let c = update_of(Held { comp: wide("a"), attributes: vec![2, 1, 1], ..Held::default() });
    assert_eq!(kinds(&c), [(0..1, Converted)]);
}

#[test]
fn surrogates_and_combining_marks() {
    // A character beyond the first plane, then e with a combining accent.
    let text = wide("𠮷e\u{301}");
    let c = update_of(Held { comp: text.clone(), attributes: vec![1, 2, 0, 0], cursor: 1, ..Held::default() });
    assert_eq!(c.text, text);
    assert_eq!(kinds(&c), [(0..2, Target), (2..4, Input)]);
    assert_eq!(c.cursor, 0);
    // Unpaired halves are replaced, and the length stays.
    let c = update_of(Held { comp: vec![0xDC00, 0x61, 0xD800], cursor: 3, ..Held::default() });
    assert_eq!(c.text, [0xFFFD, 0x61, 0xFFFD]);
    assert_eq!(c.cursor, 3);
    let held = Held { result: vec![0xD842, 0xDFB7, 0xD800], ..Held::default() };
    let events = Ime::new().composition(RESULT, |what, b| held.get(what, b));
    assert!(events == [committed("𠮷\u{FFFD}")]);
}

#[test]
fn cursor_stays_in_range() {
    for (given, taken) in [(-2, 0), (-1, 0), (0, 0), (2, 2), (3, 3), (4, 3), (0x1_0001, 1), (i32::MAX, 3)] {
        let c = update_of(Held { comp: wide("abc"), cursor: given, ..Held::default() });
        assert_eq!(c.cursor, taken, "{given}");
    }
}

#[test]
fn failures_and_lengths_that_change() {
    // Every call fails, as without a context.
    let ime = Ime::new();
    assert_eq!(ime.composition(RESULT | COMP, |_, _| -2), []);
    ime.start();
    assert_eq!(ime.composition(COMP, |_, _| -1), [Cancelled]);
    // The length answers, the content does not.
    assert_eq!(read(&mut |_, b| if b.is_some() { -1 } else { 4 }, COMP), [0u8; 0]);
    // Lengths per call: asked, filled, asked again.
    let script = |lengths: &[i32]| {
        let mut calls = lengths.iter();
        read(
            &mut |_, b| {
                if let Some(b) = b {
                    b.fill(7);
                }
                *calls.next().unwrap()
            },
            COMP,
        )
    };
    assert_eq!(script(&[6, 2, 2]), [7, 7]);
    assert_eq!(script(&[2, 2, 6, 6, 6, 6]), [7; 6]);
    assert_eq!(script(&[4, 99, 4]), [7; 4]);
    assert_eq!(script(&[2, 2, 4, 4, 4, 6, 6, 6, 8]), [0u8; 0]);
    // An odd byte is left out.
    assert_eq!(units(&[0x61, 0, 0x62]), [0x61]);
}

#[test]
fn debug_shows_no_text() {
    let held = Held { result: wide("secret"), comp: wide("hidden"), cursor: 1, ..Held::default() };
    let events = Ime::new().composition(RESULT | COMP, |what, b| held.get(what, b));
    let shown = format!("{events:?} {events:#?}");
    assert!(shown.contains("Committed(..)") && shown.contains("units: 6"));
    for secret in ["secret", "hidden", "115, 101", "104, 105"] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
