//! The whole life of a drag, one event after another.
use fastedit_core::drag::Drag;

const SLACK: (i32, i32) = (4, 4);

#[test]
fn a_click_that_wanders_a_little_is_not_a_drag() {
    let mut d = Drag::default();
    assert!(!d.motion((50, 50), SLACK));
    d.press(7, (100, 20));
    for at in [(100, 20), (104, 24), (96, 16)] {
        assert!(!d.motion(at, SLACK), "{at:?}");
        assert_eq!(d.dragging(), None);
    }
    assert_eq!(d.release(), None);
}

#[test]
fn moving_far_enough_starts_a_drag_which_stays_one_until_let_go() {
    for far in [(105, 20), (95, 20), (100, 25), (100, 15)] {
        let mut d = Drag::default();
        d.press(7, (100, 20));
        assert!(d.motion(far, SLACK), "{far:?}");
        assert_eq!(d.dragging(), Some((7, far)));
        // Coming back to the start does not turn it into a click again.
        assert!(d.motion((100, 20), SLACK));
        // Out of the window and in again.
        assert!(d.motion((-300, -40), SLACK));
        assert!(d.motion((10, 10), SLACK));
        assert_eq!(d.release(), Some(7));
        assert_eq!((d.release(), d.dragging()), (None, None));
    }
}

#[test]
fn a_cancelled_drag_drops_nothing() {
    let mut d = Drag::default();
    assert!(!d.cancel());
    // Only held: nothing to report, and nothing left.
    d.press(7, (0, 0));
    assert!(!d.cancel());
    assert!(!d.motion((90, 0), SLACK));
    d.press(7, (0, 0));
    d.motion((90, 0), SLACK);
    assert!(d.cancel());
    assert!(!d.motion((120, 0), SLACK));
    assert_eq!((d.dragging(), d.release()), (None, None));
}

#[test]
fn a_drag_ends_when_its_tab_is_taken_away() {
    let mut d = Drag::default();
    d.press(7, (0, 0));
    d.motion((90, 0), SLACK);
    d.check(|t| t == 7);
    assert!(d.dragging().is_some());
    d.check(|_| false);
    assert_eq!((d.dragging(), d.release()), (None, None));
    // The same while merely held.
    d.press(8, (0, 0));
    d.check(|_| false);
    assert!(!d.motion((90, 0), SLACK));
}

#[test]
fn drag_thresholds_use_their_own_axis_in_both_directions() {
    for sign in [-1, 1] {
        for far in [(3 * sign, 0), (0, 7 * sign)] {
            let mut drag = Drag::default();
            drag.press(17, (0, 0));
            assert!(!drag.motion((2 * sign, 6 * sign), (2, 6)));
            assert!(drag.motion(far, (2, 6)));
            assert_eq!(drag.release(), Some(17));
        }
    }
}
