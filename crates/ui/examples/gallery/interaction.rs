//! Input decisions that need no Windows handles.
use fast_ui::input::Event;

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
