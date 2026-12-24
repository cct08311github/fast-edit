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
    /// `commit` or `cancel`, answered during the call with these, and what it says.
    Ask(&'static [(u32, &'static str, &'static str)], Finish),
}

#[test]
fn message_orders() {
    use Finish::{Ended, GivenUp, StillComposing};
    use Step::{Ask, Comp, End, Start};
    const MOVED: u32 = GCS_CURSORPOS;
    const ATTRIBUTES: u32 = GCS_COMPATTR;
    let c = |comp| Comp(COMP, "", comp);
    let r = |result| Comp(RESULT, result, "");
    type Table = Vec<(&'static str, Vec<(Step, Vec<Event>)>)>;
    let table: Table = vec![
        (
            "ordinary commit",
            vec![
                (Start, vec![Started]),
                (c("ㄓ"), vec![updated("ㄓ")]),
                (c("中"), vec![updated("中")]),
                (r("中"), vec![committed("中")]),
                (End, vec![]),
            ],
        ),
        (
            "cancel by an empty composition",
            vec![(Start, vec![Started]), (c("a"), vec![updated("a")]), (c(""), vec![Cancelled]), (End, vec![])],
        ),
        (
            "cancel by no flags",
            vec![
                (Start, vec![Started]),
                (c("a"), vec![updated("a")]),
                (Comp(0, "", ""), vec![Cancelled]),
                (End, vec![]),
            ],
        ),
        (
            "cancel by the end alone, as when the input method is switched",
            vec![(Start, vec![Started]), (c("a"), vec![updated("a")]), (End, vec![Cancelled]), (End, vec![])],
        ),
        ("start and end with nothing between", vec![(Start, vec![Started]), (End, vec![Cancelled])]),
        ("start twice", vec![(Start, vec![Started]), (Start, vec![])]),
        (
            "commit and a new composition in one message",
            vec![
                (Start, vec![Started]),
                (c("zhongwen"), vec![updated("zhongwen")]),
                (Comp(RESULT | COMP, "中", "wen"), vec![committed("中"), Started, updated("wen")]),
                (r("文"), vec![committed("文")]),
                (End, vec![]),
            ],
        ),
        (
            "both at once while composing starts anew",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Comp(RESULT | COMP, "啊", "b"), vec![committed("啊"), Started, updated("b")]),
            ],
        ),
        (
            "both at once without a start",
            vec![(Comp(RESULT | COMP, "中", "w"), vec![committed("中"), Started, updated("w")])],
        ),
        (
            "commit with an empty new composition",
            vec![(Start, vec![Started]), (Comp(RESULT | COMP, "中", ""), vec![committed("中")]), (End, vec![])],
        ),
        ("update without a start", vec![(c("a"), vec![Started, updated("a")]), (c("ab"), vec![updated("ab")])]),
        (
            "update after the end",
            vec![(Start, vec![Started]), (End, vec![Cancelled]), (c("a"), vec![Started, updated("a")])],
        ),
        ("result with no composition, such as punctuation", vec![(r("，"), vec![committed("，")]), (End, vec![])]),
        (
            "end before the result",
            vec![
                (Start, vec![Started]),
                (c("a"), vec![updated("a")]),
                (End, vec![Cancelled]),
                (r("啊"), vec![committed("啊")]),
            ],
        ),
        ("empty result", vec![(Start, vec![Started]), (r(""), vec![Cancelled]), (End, vec![])]),
        (
            "cursor or attributes alone read the text again",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Comp(MOVED, "", "a"), vec![updated("a")]),
                (Comp(ATTRIBUTES, "", "a"), vec![updated("a")]),
                (Comp(MOVED, "", ""), vec![]),
            ],
        ),
        ("cursor while not composing", vec![(Comp(MOVED | ATTRIBUTES, "", "a"), vec![])]),
        ("nothing to cancel", vec![(Comp(0, "", ""), vec![]), (c(""), vec![]), (End, vec![])]),
        (
            "commit answered",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Ask(&[(RESULT, "啊", "")], Ended), vec![committed("啊")]),
                (End, vec![]),
            ],
        ),
        ("cancel answered", vec![(c("a"), vec![Started, updated("a")]), (Ask(&[(0, "", "")], Ended), vec![Cancelled])]),
        (
            "answered with a new composition",
            vec![
                (c("ab"), vec![Started, updated("ab")]),
                (Ask(&[(RESULT | COMP, "啊", "b")], StillComposing), vec![committed("啊"), Started, updated("b")]),
                (Ask(&[], GivenUp), vec![]),
            ],
        ),
        (
            "no answer, then the result comes late",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Ask(&[], GivenUp), vec![]),
                (r("啊"), vec![committed("啊")]),
                (End, vec![]),
            ],
        ),
        (
            "no answer, then the end or a cancel comes late",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Ask(&[], GivenUp), vec![]),
                (Comp(0, "", ""), vec![]),
                (End, vec![]),
            ],
        ),
        (
            "no answer, then composing goes on",
            vec![
                (c("a"), vec![Started, updated("a")]),
                (Ask(&[], GivenUp), vec![]),
                (c("ab"), vec![Started, updated("ab")]),
            ],
        ),
        ("commit with nothing composing", vec![(Ask(&[], Ended), vec![])]),
    ];
    for (name, steps) in table {
        let ime = Ime::new();
        for (i, (step, expected)) in steps.into_iter().enumerate() {
            let got: Vec<Event> = match step {
                Start => ime.start_message().into_iter().collect(),
                Comp(flags, result, comp) => send(&ime, flags, result, comp),
                End => ime.end_message().into_iter().collect(),
                Ask(answers, said) => {
                    let mut events = vec![];
                    let got = ime.settle(|| {
                        for &(flags, result, comp) in answers {
                            events.extend(send(&ime, flags, result, comp));
                        }
                    });
                    assert_eq!(got, said, "{name}, step {i}");
                    assert_eq!(ime.composing(), said == StillComposing, "{name}, step {i}");
                    events
                }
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
    for (given, taken) in [(-2, 0), (-1, 0), (0, 0), (1, 1), (2, 2), (3, 3), (4, 3), (0x1_0001, 1), (i32::MAX, 3)] {
        let c = update_of(Held { comp: wide("abc"), cursor: given, ..Held::default() });
        assert_eq!(c.cursor, taken, "{given}");
    }
}

#[test]
fn the_cursor_moves_alone() {
    let ime = Ime::new();
    for (flags, cursor) in [(COMP, 3), (GCS_CURSORPOS, 0), (GCS_CURSORPOS, 2), (GCS_CURSORPOS, 1)] {
        let held = Held { comp: wide("abc"), cursor, ..Held::default() };
        match ime.composition(flags, |what, b| held.get(what, b)).pop() {
            Some(Event::Updated(c)) => assert_eq!(c.cursor, cursor as usize),
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_new_composition_places_the_caret_again() {
    let ime = Ime::new();
    let told = Some([1, 2, 3, 4]);
    ime.placed.set(told);
    ime.start_message();
    assert_eq!(ime.placed.get(), None);
    ime.placed.set(told);
    send(&ime, COMP, "", "a");
    assert_eq!(ime.placed.get(), told);
    send(&ime, RESULT | COMP, "a", "b");
    assert_eq!(ime.placed.get(), None);
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }

    /// A composition message with any of the flags, content that may be empty and calls
    /// that may fail. What the program should get of it is noted in `expected`.
    fn message(&mut self, ime: &Ime, expected: &mut Expected) -> Vec<Event> {
        let mut flags = 0;
        for flag in [GCS_RESULTSTR, GCS_COMPSTR, GCS_COMPATTR, GCS_CURSORPOS] {
            if self.below(2) == 0 {
                flags |= flag;
            }
        }
        // Each result and composition is unlike all others.
        expected.messages += 1;
        let n = expected.messages;
        let result = if self.below(4) == 0 { String::new() } else { format!("r{n}") };
        let comp = if self.below(4) == 0 { String::new() } else { format!("c{n}") };
        let cursor = self.below(8) as i32;
        let held = Held { result: wide(&result), comp: wide(&comp), cursor, ..Held::default() };
        let fails = self.below(10) == 0;
        let moved = ime.composing() && flags & (GCS_RESULTSTR | GCS_COMPSTR) == 0 && flags != 0;
        if !fails {
            if flags & GCS_RESULTSTR != 0 && !result.is_empty() {
                expected.committed.push(result);
            }
            if (flags & GCS_COMPSTR != 0 || moved) && !comp.is_empty() {
                let text = wide(&comp);
                expected.updated.push(((cursor as usize).min(text.len()), text));
            }
        }
        ime.composition(flags, |what, b| if fails { -1 } else { held.get(what, b) })
    }
}

#[derive(Default)]
struct Expected {
    messages: u32,
    committed: Vec<String>,
    updated: Vec<(usize, Vec<u16>)>,
}

#[test]
fn any_order_of_messages_keeps_the_rules() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    // How often each answer of `commit` came up.
    let mut answers_seen = [0; 3];
    for run in 0..3000 {
        let ime = Ime::new();
        // What a program that follows the events shows as being composed.
        let mut shown = false;
        let mut expected = Expected::default();
        let (mut committed, mut updated) = (vec![], vec![]);
        for step in 0..=40 {
            let at = format!("run {run}, step {step}");
            let mut finish = None;
            let was = shown;
            let events = match if step == 40 { 1 } else { random.below(8) } {
                0 => ime.start_message().into_iter().collect(),
                1 => ime.end_message().into_iter().collect(),
                2 => {
                    let mut events = vec![];
                    let answers = random.below(3);
                    finish = Some(ime.settle(|| {
                        for _ in 0..answers {
                            events.extend(random.message(&ime, &mut expected));
                        }
                    }));
                    events
                }
                _ => random.message(&ime, &mut expected),
            };
            let (mut updates, mut ends) = (0, 0);
            for event in events {
                match event {
                    Started => {
                        assert!(!shown, "{at}");
                        shown = true;
                    }
                    Event::Updated(c) => {
                        assert!(shown, "{at}");
                        updates += 1;
                        updated.push((c.cursor, c.text));
                    }
                    Committed(text) => {
                        committed.push(text);
                        ends += 1;
                        shown = false;
                    }
                    Cancelled => {
                        assert!(shown, "{at}");
                        ends += 1;
                        shown = false;
                    }
                }
            }
            match finish {
                // The events alone have cleared what was shown.
                Some(Finish::Ended) => {
                    assert!(!shown && (!was || ends > 0), "{at}");
                    answers_seen[0] += 1;
                }
                // Nothing ended it and nothing new came, so the program drops it.
                Some(Finish::GivenUp) => {
                    assert!(was && shown && updates == 0, "{at}");
                    shown = false;
                    answers_seen[1] += 1;
                }
                Some(Finish::StillComposing) => {
                    assert!(was && shown && updates > 0, "{at}");
                    answers_seen[2] += 1;
                }
                None => {}
            }
            assert_eq!(shown, ime.composing(), "{at}");
        }
        // The last step ended the composition.
        assert!(!shown);
        assert_eq!(committed, expected.committed, "run {run}");
        assert_eq!(updated, expected.updated, "run {run}");
    }
    assert!(answers_seen.iter().all(|&n| n > 100), "{answers_seen:?}");
}

#[test]
fn failures_and_lengths_that_change() {
    // Every call fails, as without a context.
    let ime = Ime::new();
    assert_eq!(ime.composition(RESULT | COMP, |_, _| -2), []);
    ime.start_message();
    assert_eq!(ime.composition(COMP, |_, _| -1), [Cancelled]);
    // Lengths the two calls answer with, and what is kept of a content of sevens.
    let cases: [(&[i32], usize); 6] = [(&[6, 6], 6), (&[6, 2], 2), (&[2, 6], 2), (&[4, -1], 0), (&[0], 0), (&[-2], 0)];
    for (lengths, kept) in cases {
        let mut calls = lengths.iter();
        let got = read(
            &mut |_, b| {
                if let Some(b) = b {
                    b.fill(7);
                }
                *calls.next().unwrap()
            },
            COMP,
        );
        assert_eq!(got, vec![7; kept], "{lengths:?}");
        assert_eq!(calls.next(), None);
    }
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
