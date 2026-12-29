//! Input decisions that need no Windows handles.
use fast_ui::input::Event;
use fast_ui::paint::Rect;
use std::ops::Range;

/// The target at press time owns the whole drag, even after a resize or a timeout.
#[derive(Default)]
pub(super) enum ToastPress {
    #[default]
    Idle,
    Toast,
    Outside,
}

impl ToastPress {
    pub(super) fn absorbs(&mut self, event: Event, toast: Option<Rect>) -> bool {
        let hit = |x, y| toast.is_some_and(|rect| rect.contains(x, y));
        match event {
            Event::Down(x, y) | Event::DoubleClick(x, y) => {
                let covered = hit(x, y);
                *self = if covered { Self::Toast } else { Self::Outside };
                covered
            }
            Event::Move(x, y) | Event::Up(x, y) => {
                let covered = match self {
                    Self::Toast => true,
                    Self::Outside => false,
                    Self::Idle => hit(x, y),
                };
                if matches!(event, Event::Up(..)) {
                    *self = Self::Idle;
                }
                covered
            }
            Event::CaptureLost => {
                *self = Self::Idle;
                false
            }
            _ => false,
        }
    }
}

/// EndDraw can be the first place where Direct2D reports a lost target.
pub(super) fn finish_draw<E>(
    drawn: Result<(), E>,
    ended: Result<(), E>,
    lost: impl FnOnce(&E) -> bool,
) -> Result<(), E> {
    match ended {
        Err(error) if lost(&error) => Err(error),
        other => drawn.and(other),
    }
}

/// Only device loss warrants an immediate retry, and then only once.
pub(super) fn paint_with_retry<E>(
    mut draw: impl FnMut(bool) -> Result<(), E>,
    lost: impl FnOnce(&E) -> bool,
) -> Result<(), E> {
    match draw(false) {
        Err(error) if lost(&error) => draw(true),
        result => result,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum EditText {
    Complete(String),
    Pending,
}

pub(super) fn decode(units: &[u16]) -> Option<EditText> {
    // EN_CHANGE can arrive between the two WM_CHAR messages of a single character.
    if let Some((0xD800..=0xDBFF, prefix)) = units.split_last() {
        return char::decode_utf16(prefix.iter().copied()).all(|c| c.is_ok()).then_some(EditText::Pending);
    }
    String::from_utf16(units).ok().map(EditText::Complete)
}

/// The query after the last @ before a collapsed UTF-16 caret, as a byte range.
/// Reject positions inside a surrogate pair or past the end of this edit snapshot.
pub(super) fn mention_at(text: &str, mut units: usize) -> Option<Range<usize>> {
    let mut end = 0;
    for c in text.chars() {
        if units == 0 {
            break;
        }
        units = units.checked_sub(c.len_utf16())?;
        end += c.len_utf8();
    }
    if units != 0 {
        return None;
    }
    let query = text[..end].rfind('@')? + 1..end;
    (!text[query.clone()].contains(char::is_whitespace)).then_some(query)
}

/// Given a range returned by mention_at on this snapshot, keep the suffix and
/// return a terminated EDIT value and the new caret in UTF-16 units.
pub(super) fn complete_mention(text: &str, query: Range<usize>, name: &str) -> (Vec<u16>, usize) {
    let mut value: Vec<u16> = text[..query.start].encode_utf16().chain(name.encode_utf16()).collect();
    value.push(u16::from(b' '));
    let caret = value.len();
    value.extend(text[query.end..].encode_utf16().chain([0]));
    (value, caret)
}

#[derive(Default, PartialEq, Eq)]
pub(super) enum ListClick {
    #[default]
    Idle,
    Closed,
    IgnoreRelease,
}

impl ListClick {
    pub(super) fn absorbs(&mut self, event: Event) -> bool {
        match event {
            Event::Down(..) => *self = Self::Idle,
            Event::DoubleClick(..) if *self == Self::Closed => {
                *self = Self::IgnoreRelease;
                return true;
            }
            Event::Up(..) if *self == Self::IgnoreRelease => {
                *self = Self::Idle;
                return true;
            }
            _ => {}
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_target_cannot_be_masked_by_an_earlier_drawing_failure() {
        for (drawn, ended, expected) in [
            (Ok(()), Ok(()), Ok(())),
            (Err("draw"), Ok(()), Err("draw")),
            (Ok(()), Err("end"), Err("end")),
            (Err("draw"), Err("end"), Err("draw")),
            (Err("draw"), Err("lost"), Err("lost")),
            (Err("lost"), Err("end"), Err("lost")),
        ] {
            assert_eq!(finish_draw(drawn, ended, |error| *error == "lost"), expected);
        }
    }

    #[test]
    fn mentions_use_the_utf16_insertion_point_and_keep_everything_after_it() {
        for (prefix, query, tail) in [
            ("", "", "A 確認"),
            ("字📝", "王", "確認 @另一人"),
            ("@舊的 ", "王小", " 📝"),
            ("@先前@", "", "A"),
        ] {
            let before = format!("{prefix}@{query}");
            let text = format!("{before}{tail}");
            let range = mention_at(&text, before.encode_utf16().count()).unwrap();
            assert_eq!(&text[range.clone()], query);
            let (updated, at) = complete_mention(&text, range, "王小明");
            let expected = format!("{prefix}@王小明 ");
            assert_eq!(at, expected.encode_utf16().count());
            assert_eq!(updated.last(), Some(&0));
            assert_eq!(String::from_utf16(&updated[..updated.len() - 1]).unwrap(), format!("{expected}{tail}"));
        }
        for (text, at) in [("前@王", 1), ("@王 甲", 4), ("@王\t", 3), ("@📝", 2), ("@王", 5)] {
            assert_eq!(mention_at(text, at), None);
        }
    }

    #[test]
    fn only_a_lost_target_gets_one_retry() {
        for (first, second, expected, retries) in [
            (Ok(()), Ok(()), Ok(()), 0),
            (Err("create"), Ok(()), Err("create"), 0),
            (Err("resize"), Ok(()), Err("resize"), 0),
            (Err("draw"), Ok(()), Err("draw"), 0),
            (Err("end"), Ok(()), Err("end"), 0),
            (Err("lost"), Ok(()), Ok(()), 1),
            (Err("lost"), Err("lost"), Err("lost"), 1),
            (Err("lost"), Err("create"), Err("create"), 1),
        ] {
            let mut calls = 0;
            let result = paint_with_retry(|new_target| {
                assert_eq!(new_target, calls == 1);
                calls += 1;
                if new_target { second } else { first }
            }, |error| *error == "lost");
            assert_eq!(result, expected);
            assert_eq!(calls, retries + 1);
        }
    }

    #[test]
    fn toast_presses_absorb_the_release_even_if_the_message_moves_or_closes() {
        let mut press = ToastPress::default();
        let toast = Some(Rect::new(10.0, 10.0, 60.0, 20.0));
        assert!(!press.absorbs(Event::Move(2.0, 4.0), toast));
        assert!(press.absorbs(Event::Move(11.0, 12.0), toast));
        assert!(press.absorbs(Event::Down(11.0, 12.0), toast));
        assert!(press.absorbs(Event::Move(2.0, 4.0), None));
        assert!(!press.absorbs(Event::Leave, None));
        assert!(press.absorbs(Event::Up(2.0, 4.0), None));
        assert!(!press.absorbs(Event::Up(2.0, 4.0), toast));
        assert!(press.absorbs(Event::DoubleClick(12.0, 12.0), toast));
        assert!(!press.absorbs(Event::CaptureLost, toast));
        assert!(!press.absorbs(Event::Up(2.0, 4.0), None));
    }

    #[test]
    fn a_drag_started_outside_a_toast_keeps_its_moves_and_release() {
        let mut press = ToastPress::default();
        let toast = Some(Rect::new(10.0, 10.0, 60.0, 20.0));
        for start in [Event::Down(5.0, 5.0), Event::DoubleClick(5.0, 5.0)] {
            assert!(!press.absorbs(start, toast));
            assert!(!press.absorbs(Event::Move(12.0, 12.0), toast));
            assert!(!press.absorbs(Event::Up(12.0, 12.0), toast));
            assert!(press.absorbs(Event::Move(12.0, 12.0), toast));
            assert!(!press.absorbs(start, None));
            assert!(!press.absorbs(Event::CaptureLost, toast));
            assert!(press.absorbs(Event::Move(12.0, 12.0), toast));
        }
    }

    #[test]
    fn only_a_trailing_high_surrogate_can_wait_for_the_next_change() {
        use EditText::*;
        assert_eq!(decode(&[65, 0xD83D]), Some(Pending));
        assert_eq!(decode(&[65, 0xD83D, 0xDCDD]), Some(Complete("A📝".into())));
        assert_eq!(decode(&[]), Some(Complete(String::new())));
        for malformed in [&[0xDC00][..], &[0xD800, 65], &[0xD800, 0xD800], &[0xDC00, 0xD800]] {
            assert_eq!(decode(malformed), None);
        }
    }

    #[test]
    fn a_list_click_consumes_only_the_second_half_of_the_same_double_click() {
        let mut click = ListClick::Closed;
        let (down, double, up) = (Event::Down(5.0, 2.0), Event::DoubleClick(5.0, 2.0), Event::Up(5.0, 2.0));
        assert!(!click.absorbs(Event::CaptureLost));
        assert!(!click.absorbs(Event::Move(5.0, 2.0)));
        assert!(click.absorbs(double));
        assert!(click.absorbs(up));
        assert!(!click.absorbs(down));
        assert!(!click.absorbs(up));
        assert!(!click.absorbs(double));
        click = ListClick::Closed;
        assert!(!click.absorbs(down));
        assert!(!click.absorbs(up));
        assert!(!click.absorbs(double));
    }
}
