//! Input decisions that need no Windows handles.
use fast_ui::input::Event;
use fast_ui::paint::Rect;

/// The overlay owns the whole press, even after a resize or a timeout.
#[derive(Default)]
pub(super) struct ToastPress(bool);

impl ToastPress {
    pub(super) fn absorbs(&mut self, event: Event, toast: Option<Rect>) -> bool {
        let hit = |x, y| toast.is_some_and(|rect| rect.contains(x, y));
        match event {
            Event::Down(x, y) | Event::DoubleClick(x, y) => {
                self.0 = hit(x, y);
                self.0
            }
            Event::Move(x, y) => self.0 || hit(x, y),
            Event::Up(x, y) => std::mem::take(&mut self.0) || hit(x, y),
            Event::CaptureLost => {
                self.0 = false;
                false
            }
            _ => false,
        }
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
        assert!(!press.absorbs(Event::Down(5.0, 5.0), toast));
        assert!(press.absorbs(Event::Up(12.0, 12.0), toast));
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
