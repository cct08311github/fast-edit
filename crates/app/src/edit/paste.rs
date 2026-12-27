//! Pasting: small at once, large made ready away from the screen.
use super::{Cmd, PASTE_NOW, UNPAIRED};
use crate::app::App;
use crate::window::{posted_alone, run_posted};
use fastedit_core::{Access, Enc};
use std::sync::Arc;
use windows::Win32::Foundation::HWND;

fn app(text: &str) -> App {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    a.tab_mut().buf.doc.edit(0, 0, text.as_bytes(), 0, fastedit_core::EditKind::Single);
    a
}
fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}
fn paste(a: &mut App, units: Vec<u16>) {
    a.push(Cmd::Paste(Arc::new(units)));
}
/// More than is pasted at once, with a line break to normalise.
fn large() -> Vec<u16> {
    "字\n".encode_utf16().cycle().take(PASTE_NOW / 2 + 2).chain([0]).collect()
}
fn waiting(a: &App) -> bool {
    a.tab().buf.message == "正在貼上…"
}

#[test]
fn a_lone_surrogate_is_refused_whatever_the_size() {
    let _one = posted_alone();
    for len in [2, PASTE_NOW] {
        let mut a = app("abc");
        let mut units = vec![b'x' as u16; len];
        units[1] = 0xd800;
        paste(&mut a, units);
        run_posted(&mut a, |a| !waiting(a));
        assert_eq!(bytes(&a), b"abc");
        assert!(a.tab().buf.message.contains("不成對的代理字元"), "{}", a.tab().buf.message);
        assert!(len > 2 || a.tab().buf.message == UNPAIRED);
    }
}

#[test]
fn a_large_paste_is_converted_elsewhere_and_then_applied_in_one_step() {
    let _one = posted_alone();
    let mut a = app("abc");
    paste(&mut a, large());
    // Nothing has changed yet, and the person is told why.
    assert_eq!(bytes(&a), b"abc");
    assert!(waiting(&a));
    run_posted(&mut a, |a| !waiting(a));
    let expected = "字\r\n".repeat((PASTE_NOW / 2 + 2) / 2);
    assert_eq!(bytes(&a), [expected.as_bytes(), b"abc"].concat());
    assert!(a.tab().buf.message.is_empty());
    a.push(Cmd::Undo);
    assert_eq!(bytes(&a), b"abc");
}

#[test]
fn a_large_paste_is_dropped_if_text_selection_encoding_or_composition_changed() {
    let _one = posted_alone();
    let changes: [fn(&mut App); 4] = [
        |a| a.push(Cmd::Insert("!".into(), fastedit_core::EditKind::Typing)),
        |a| a.push(Cmd::Select(0, 1)),
        |a| a.tab_mut().buf.crlf = false,
        |a| a.tab_mut().view.comp = Some((vec![0x3105], 1)),
    ];
    for change in changes {
        let mut a = app("abc");
        paste(&mut a, large());
        change(&mut a);
        let kept = bytes(&a);
        run_posted(&mut a, |a| a.tab().buf.message.contains("沒有貼上"));
        assert_eq!(bytes(&a), kept);
    }
    // Another encoding with the same revision.
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    paste(&mut a, large());
    a.tab_mut().set_encoding(Enc::Big5);
    run_posted(&mut a, |a| a.tab().buf.message.contains("沒有貼上"));
    assert!(bytes(&a).is_empty());
}
