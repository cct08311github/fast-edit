//! Exercise the same DirectWrite rows, byte mapping and commands used by the window.
use super::{Cmd, Move};
use crate::app::App;
use fastedit_core::{Access, Document, Enc, Snapshot, Source};
use windows::Win32::Foundation::HWND;

fn bytes(a: &App) -> Vec<u8> {
    let s = a.tab().buf.doc.snapshot();
    s.read(0, s.len(), Access::Block).unwrap()
}

fn check(a: &mut App, enc: Enc, before: &[u8], ch: char, after: &[u8], tag: bool) {
    let middle = enc.encode(&ch.to_string()).unwrap();
    let original = [before, &middle, after].concat();
    let without = [before, after].concat();
    let source = Source::from_bytes(original.clone(), enc);
    a.tab_mut().reset(Document::new(Snapshot::from_source(source.clone(), enc)), source);
    let start = before.len() as u64;
    let end = start + middle.len() as u64;
    a.push(Cmd::Select(start, start));
    a.push(Cmd::Move(Move::Right, false));
    assert_eq!(a.tab().view.caret, end, "{enc:?}, U+{:x}, {start}", ch as u32);
    assert_eq!(bytes(a), original);
    // A selector can share its cluster with the preceding ideograph.
    // A tag is displayed as an independent glyph.
    if tag {
        a.push(Cmd::Move(Move::Left, false));
        assert_eq!(a.tab().view.caret, start);
        a.push(Cmd::Move(Move::Right, false));
        a.push(Cmd::Backspace);
        assert_eq!(bytes(a), without);
        a.push(Cmd::Undo);
        assert_eq!(bytes(a), original);
    }
    a.push(Cmd::Select(start, start));
    a.push(Cmd::Delete);
    assert_eq!(bytes(a), without, "{enc:?}, U+{:x}, {start}", ch as u32);
    a.push(Cmd::Undo);
    assert_eq!(bytes(a), original);
    a.push(Cmd::Redo);
    assert_eq!(bytes(a), without);
    a.push(Cmd::Undo);
    assert_eq!(bytes(a), original);
}

#[test]
fn right_and_delete_advance_past_tags_and_variation_selectors() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for enc in [Enc::Utf8, Enc::Utf16Le, Enc::Utf16Be, Enc::Gb18030] {
        let before = enc.encode("A\r\n字").unwrap();
        let after = enc.encode("B\u{e007f}\0\r\n").unwrap();
        for ch in ['\u{e0001}', '\u{e0020}', '\u{e0061}', '\u{e007f}', '\u{e0100}', '\u{e01ef}'] {
            check(&mut a, enc, &before, ch, &after, ch < '\u{e0100}');
        }
    }
}

#[test]
fn editing_a_tag_at_a_layout_or_row_cut_preserves_even_malformed_neighbors() {
    let mut a = App::new(HWND::default(), 96.0).unwrap();
    for len in [255, 256, 511, 512, 2045, 2046, 2047, 2048] {
        let mut before = vec![b'a'; len];
        before[0] = 0xff;
        check(&mut a, Enc::Utf8, &before, '\u{e0021}', b"\x80Z\r\n", true);
    }
}
