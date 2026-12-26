//! Resolve an open request on the indexed snapshot, off the window thread.
use fastedit_core::{Access, Enc, Snapshot};
use std::sync::atomic::{AtomicBool, Ordering};

const STEP: usize = 64 * 1024;

/// The protocol counts lines and Unicode code points from one. The editor
/// stores byte offsets, including the BOM before the first editable byte.
pub(super) fn position(
    s: &Snapshot,
    start: u64,
    line: u64,
    column: u64,
    cancel: &AtomicBool,
) -> Option<u64> {
    if cancel.load(Ordering::Relaxed) {
        return None;
    }
    let last = s.newlines()?;
    let line = line.saturating_sub(1).min(last);
    let mut at = s.line_start(line, Access::Block)?.max(start.min(s.len()));
    let mut left = column.saturating_sub(1);
    if left == 0 || at == s.len() {
        return (!cancel.load(Ordering::Relaxed)).then_some(at);
    }

    // As in the view, CR stands alone only in a CR-only document.
    let end = if line == last {
        s.len()
    } else {
        let next = s.line_start(line + 1, Access::Block)?;
        let unit = s.enc.unit() as u64;
        let tail = s.read(next.saturating_sub(2 * unit), next, Access::Block)?;
        match s.enc.decode(&tail).text.as_slice() {
            [.., 13] if s.cr_only() => next.checked_sub(unit)?,
            [13, 10] if !s.cr_only() => next.checked_sub(2 * unit)?,
            [.., 10] if !s.cr_only() => next.checked_sub(unit)?,
            _ => return None, // The bytes no longer agree with the index.
        }
    };

    let mut buf = Vec::new();
    while left > 0 && at < end {
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        // No supported encoding has more code points than bytes.
        if left >= end - at {
            return Some(end);
        }
        // Up to four bytes per code point. Look ahead so even the last
        // character starting in this block is decoded in full.
        let n = (end - at)
            .min((STEP + 3) as u64)
            .min(left.saturating_mul(4));
        s.read_into(at, at + n, &mut buf).ok()?;
        if s.enc.unit() == 1 && buf.is_ascii() {
            let take = left.min(n);
            at += take;
            left -= take;
            continue;
        }
        let mut i = 0;
        while i < buf.len().min(STEP) && left > 0 {
            let width = s.enc.char_len(&buf[i..]).0;
            // Some Big5 pairs with this lead decode to two code points.
            // Both share a byte offset in the editor's decoded text.
            if s.enc == Enc::Big5 && buf[i] == 0x88 && width == 2 {
                let d = s.enc.decode(&buf[i..i + width]);
                if char::decode_utf16(d.text).nth(1).is_some() {
                    left -= 1;
                    if left == 0 {
                        break;
                    }
                }
            }
            i += width;
            left -= 1;
        }
        at += i as u64;
    }
    (!cancel.load(Ordering::Relaxed)).then_some(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use fastedit_core::Source;

    fn locate(enc: Enc, bytes: Vec<u8>) -> impl Fn(u64, u64) -> u64 {
        let start = enc.bom(&bytes) as u64;
        let s = Snapshot::from_source(Source::from_bytes(bytes, enc), enc);
        move |line, column| position(&s, start, line, column, &AtomicBool::new(false)).unwrap()
    }

    #[test]
    fn counts_code_points_after_the_bom_and_clamps_to_editable_line_ends() {
        let at = locate(
            Enc::Utf8,
            "\u{feff}A🎨e\u{301}\t東\r\n\r\nx\ry\n".as_bytes().to_vec(),
        );
        assert_eq!(at(0, 0), 3);
        assert_eq!(
            (1..=7).map(|c| at(1, c)).collect::<Vec<_>>(),
            [3, 4, 8, 9, 11, 12, 15]
        );
        assert_eq!(at(1, u64::MAX), 15);
        assert_eq!(at(2, u64::MAX), 17);
        // A lone CR is a control character on the same line, as in the editor.
        assert_eq!(
            (1..=4).map(|c| at(3, c)).collect::<Vec<_>>(),
            [19, 20, 21, 22]
        );
        assert_eq!(at(u64::MAX, u64::MAX), 23);
        assert_eq!(locate(Enc::Utf8, vec![])(u64::MAX, 1), 0);
        assert_eq!(locate(Enc::Utf8, vec![0xef, 0xbb, 0xbf])(1, 9), 3);
    }

    #[test]
    fn utf16_counts_a_surrogate_pair_once_in_both_byte_orders() {
        for enc in [Enc::Utf16Le, Enc::Utf16Be] {
            let at = locate(enc, enc.encode("\u{feff}漢🌱e\u{301}\r\nかな").unwrap());
            assert_eq!(
                (1..=5).map(|c| at(1, c)).collect::<Vec<_>>(),
                [2, 4, 8, 10, 12]
            );
            assert_eq!(at(1, u64::MAX), 12);
            assert_eq!(at(u64::MAX, 2), 18);
            assert_eq!(at(u64::MAX, u64::MAX), 20);
        }
    }

    #[test]
    fn legacy_encodings_use_the_original_byte_offsets() {
        let at = locate(Enc::Gb18030, Enc::Gb18030.encode("中🌱あ\r\n日").unwrap());
        assert_eq!((1..=4).map(|c| at(1, c)).collect::<Vec<_>>(), [0, 2, 6, 8]);
        assert_eq!(at(2, 1), 10);
        let at = locate(Enc::Big5, Enc::Big5.encode("中文\n日本語").unwrap());
        assert_eq!(at(1, 2), 2);
        assert_eq!(at(2, 3), 9);
        // The first pair expands to Ê and a combining macron, the next to Ê alone.
        let at = locate(Enc::Big5, vec![0x88, 0x62, 0x88, 0x66, b'!']);
        assert_eq!(
            (1..=5).map(|c| at(1, c)).collect::<Vec<_>>(),
            [0, 0, 2, 4, 5]
        );
    }

    #[test]
    fn invalid_bytes_count_as_in_the_view() {
        let at = locate(Enc::Utf8, vec![0xff, b'a', 0xe2, 0x82, b'\n']);
        assert_eq!(
            (1..=5).map(|c| at(1, c)).collect::<Vec<_>>(),
            [0, 1, 2, 3, 4]
        );
        let at = locate(Enc::Utf16Le, vec![0x00, 0xd8, b'x', 0, 0x00, 0xdc, 0x01]);
        assert_eq!(
            (1..=5).map(|c| at(1, c)).collect::<Vec<_>>(),
            [0, 2, 4, 6, 7]
        );
        for enc in [Enc::Big5, Enc::Gb18030] {
            let at = locate(enc, vec![0x81, b'\r', b'\n', 0xff]);
            assert_eq!(at(1, 2), 1);
            assert_eq!(at(2, 2), 4);
        }
    }

    #[test]
    fn long_lines_cross_read_and_display_boundaries_without_splitting_characters() {
        for enc in Enc::ALL {
            let ch = if enc == Enc::Big5 { "中" } else { "🌱" };
            let unit = enc.unit();
            let count = STEP / unit - 1;
            let prefix = "a".repeat(count);
            let text = format!("x\n{prefix}{ch}z{}\r\nend", "b".repeat(3 * STEP));
            let bytes = enc.encode(&text).unwrap();
            let end = bytes.len() - 5 * unit;
            let before = (count + 2) * unit;
            let after = before + enc.encode(ch).unwrap().len();
            let at = locate(enc, bytes);
            assert_eq!(at(2, count as u64 + 1), before as u64, "{enc:?}");
            assert_eq!(at(2, count as u64 + 2), after as u64, "{enc:?}");
            assert_eq!(
                at(2, count as u64 + 3 + 2 * STEP as u64),
                (after + (1 + 2 * STEP) * unit) as u64,
                "{enc:?}"
            );
            assert_eq!(at(2, u64::MAX), end as u64, "{enc:?}");
            assert_eq!(at(3, 2), (end + 3 * unit) as u64, "{enc:?}");
        }
    }

    #[test]
    fn a_new_line_and_a_split_crlf_in_an_edited_snapshot_use_the_current_index() {
        use fastedit_core::{Document, EditKind};

        let source = Source::from_bytes(b"ab\nend".to_vec(), Enc::Utf8);
        let mut doc = Document::new(Snapshot::from_source(source, Enc::Utf8));
        doc.edit(2, 2, "\n🎨z\r".as_bytes(), 2, EditKind::Single);
        let at = |line, column| position(doc.snapshot(), 0, line, column, &AtomicBool::new(false));
        assert_eq!(at(2, 2), Some(7));
        assert_eq!(at(2, u64::MAX), Some(8));
        assert_eq!(at(3, 1), Some(10));
    }

    #[test]
    fn cr_only_line_ends_and_adjacent_empty_lines() {
        for enc in Enc::ALL {
            let at = locate(enc, enc.encode("a\r\rb\rc").unwrap());
            let unit = enc.unit() as u64;
            assert_eq!(at(1, u64::MAX), unit);
            assert_eq!(at(2, u64::MAX), 2 * unit);
            assert_eq!(at(3, 1), 3 * unit);
            assert_eq!(at(3, u64::MAX), 4 * unit);
            assert_eq!(at(4, 1), 5 * unit);
        }
    }

    #[test]
    fn cancellation_also_applies_to_shortcuts() {
        let s = Snapshot::from_source(Source::from_bytes(b"abc".to_vec(), Enc::Utf8), Enc::Utf8);
        for column in [1, 2, u64::MAX] {
            assert_eq!(position(&s, 0, 1, column, &AtomicBool::new(true)), None);
        }
    }
}
