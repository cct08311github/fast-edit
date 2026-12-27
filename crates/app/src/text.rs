//! What characters and numbers look like on screen.

use fastedit_core::pieces;

/// Characters that are invisible, or that make text read differently from what it is,
/// are shown as a visible mark.
fn stand_in(c: u16) -> u16 {
    match c {
        9 => 9,
        0..=31 => 0x2400 + c,
        127 => 0x2421,
        0x2028 | 0x2029 | 0x85 => 0x2424,
        0x80..=0x9F => 0x2426,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C => 0x21C4,
        0x200B..=0x200D | 0x2060..=0x2065 | 0xFEFF | 0xAD | 0x034F | 0x115F | 0x1160 | 0x180E | 0x3164 | 0xFFA0 => 0x237D,
        c => c,
    }
}
/// Keep every UTF-16 index aligned with the original byte map. Tags get
/// one visible supplementary character (LABEL), never two half-characters.
/// Other pairs with the same high surrogate include ideographic variation
/// selectors. They must reach the shaper intact with their base character.
fn mark(text: &mut [u16], title: bool) {
    let mut i = 0;
    while i < text.len() {
        if text[i] == 0xdb40 && matches!(text.get(i + 1), Some(0xdc01 | 0xdc20..=0xdc7f)) {
            '\u{1f3f7}'.encode_utf16(&mut text[i..i + 2]);
            i += 2;
        } else {
            text[i] = if title && text[i] == 9 { 0x2409 } else { stand_in(text[i]) };
            i += 1;
        }
    }
}

pub fn shown(text: &[u16]) -> Vec<u16> {
    let mut t = text.to_vec();
    // Long printable rows need no per-unit replacement or writes.
    if text.len() <= pieces::WHOLE || !pieces::is_simple(text) {
        mark(&mut t, false);
    }
    t
}

/// A row's text while composing at `at`: stand-ins around the composed text.
pub fn composed(text: &[u16], at: usize, comp: &[u16]) -> Vec<u16> {
    let mut t = shown(text);
    let mut at = at.min(t.len());
    if at > 0 && matches!(t[at - 1], 0xd800..=0xdbff) && matches!(t.get(at), Some(0xdc00..=0xdfff)) {
        at -= 1;
    }
    t.splice(at..at, comp.iter().copied());
    t
}
/// Clipboard text ends at its first NUL. An unpaired surrogate is refused: replacing
/// it would change what was copied without saying so.
pub fn pasted(units: &[u16]) -> Option<String> {
    let n = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    String::from_utf16(&units[..n]).ok()
}
/// For file names in titles and questions.
pub fn plain(s: &str) -> String {
    let mut t: Vec<u16> = s.encode_utf16().collect();
    mark(&mut t, true);
    String::from_utf16_lossy(&t)
}

/// DirectWrite can return a partial cluster or fall back to one unit.
/// Advance across all UTF-16 units produced by the same source character.
/// The final offset is the end of the row, never another character.
pub fn after_cluster(offsets: &[u32], at: usize, end: usize) -> usize {
    let last = offsets.len().saturating_sub(1);
    if at >= last {
        return last;
    }
    let mut next = end.clamp(at + 1, last);
    while next < last && offsets[next] == offsets[at] {
        next += 1;
    }
    next
}

/// 0 blank, 1 word, 2 punctuation, 3 other scripts such as Chinese.
pub fn class(c: u16) -> u8 {
    match c {
        0..=32 | 0x3000 | 0xA0 => 0,
        c if c < 128 && ((c as u8).is_ascii_alphanumeric() || c as u8 == b'_') => 1,
        0x3001..=0x303F | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 => 2,
        c if c < 128 => 2,
        _ => 3,
    }
}
pub fn commas(n: u64) -> String {
    let s = n.to_string();
    let mut o = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            o.push(',');
        }
        o.push(c);
    }
    o
}
pub fn size(n: u64) -> String {
    match n {
        0..=1023 => format!("{n} 位元組"),
        1024..=1048575 => format!("{:.1} KB", n as f64 / 1024.0),
        1048576..=1073741823 => format!("{:.1} MB", n as f64 / 1048576.0),
        _ => format!("{:.2} GB", n as f64 / 1073741824.0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_rows_match_marking_for_every_unit_and_supplementary_tags() {
        let mut raw = vec![b'a' as u16; pieces::WHOLE + 1];
        for c in 0..=u16::MAX {
            raw[pieces::WHOLE] = c;
            let mut expected = raw.clone();
            mark(&mut expected, false);
            assert_eq!(shown(&raw), expected, "last unit {c:x}");
        }
        for suffix in ["字", "\u{202e}", "葛\u{e0100}", "\u{e0001}", "\u{e007f}", "\u{2066}\t\0"] {
            raw.truncate(pieces::WHOLE - 1);
            raw.extend(suffix.encode_utf16());
            raw.push(b'z' as u16);
            let mut expected = raw.clone();
            mark(&mut expected, false);
            assert_eq!(shown(&raw), expected);
        }
    }

    #[test]
    fn pasted_text_ends_at_nul_and_never_replaces_a_lone_surrogate() {
        let units = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        assert_eq!(pasted(&units("甲\r\n😀\0rest")).as_deref(), Some("甲\r\n😀"));
        assert_eq!(pasted(&[]).as_deref(), Some(""));
        for lone in [[0xd800, b'a' as u16], [b'a' as u16, 0xdc00]] {
            assert_eq!(pasted(&lone), None);
        }
        // What follows the end is not part of the text.
        assert_eq!(pasted(&[b'a' as u16, 0, 0xd800]).as_deref(), Some("a"));
    }

    #[test]
    fn large_file_status_and_word_classes() {
        assert_eq!(commas(2 << 30), "2,147,483,648");
        assert_eq!(size(2 << 30), "2.00 GB");
        assert_eq!(size(513 << 20), "513.0 MB");
        assert_eq!(" 1,字".encode_utf16().map(class).collect::<Vec<_>>(), [0, 1, 2, 3]);
    }

    #[test]
    fn only_assigned_tags_are_replaced_and_supplementary_selectors_survive() {
        // Every scalar with the same high surrogate, plus both adjacent scalars.
        for value in 0xdffff..=0xe0400 {
            let original = char::from_u32(value).unwrap().to_string();
            let tag = matches!(value, 0xe0001 | 0xe0020..=0xe007f);
            let expected = if tag { "\u{1f3f7}" } else { &original };
            let text = original.encode_utf16().collect::<Vec<_>>();
            let shown = composed(&text, 0, &[]);
            assert_eq!(shown.len(), 2, "{value:x}");
            assert_eq!(String::from_utf16(&shown).unwrap(), expected, "{value:x}");
            assert_eq!(plain(&original), expected, "{value:x}");
        }
    }

    #[test]
    fn mark_rows_titles_and_composition_without_breaking_pairs_or_editing_the_source() {
        let input = "\t\u{e0001}字\u{e0100}\u{e0061}\u{e007f}😀";
        let expected = "\t\u{1f3f7}字\u{e0100}\u{1f3f7}\u{1f3f7}😀";
        let original = input.encode_utf16().collect::<Vec<_>>();
        let display = shown(&original);
        assert_eq!(String::from_utf16(&display).unwrap(), expected);
        assert_eq!(plain(input), expected.replace('\t', "\u{2409}"));
        let ime = "草\u{e0101}".encode_utf16().collect::<Vec<_>>();
        for i in 0..=original.len() {
            let out = composed(&original, i, &ime);
            assert!(String::from_utf16(&out).is_ok());
            let at = out.windows(ime.len()).position(|s| s == ime).unwrap();
            assert_eq!([&out[..at], &out[at + ime.len()..]].concat(), display);
        }
        assert_eq!(String::from_utf16(&original).unwrap(), input);
    }

    #[test]
    fn even_a_split_or_empty_cluster_moves_to_a_strictly_later_byte() {
        let map = [0, 1, 1, 5, 5, 9, 13];
        for at in [0, 1, 3, 5] {
            for end in 0..=map.len() + 1 {
                let next = after_cluster(&map, at, end);
                assert!(map[next] > map[at]);
            }
        }
        assert_eq!(after_cluster(&map, 1, 2), 3);
        assert_eq!(after_cluster(&map, 1, 5), 5);
        assert_eq!(after_cluster(&map, 6, 8), 6);
        assert_eq!(after_cluster(&[0], 0, 0), 0);
    }

    #[test]
    fn composing_keeps_marks_for_invisible_characters() {
        let text: Vec<u16> = "a\u{202E}b\u{200B}c".encode_utf16().collect();
        let comp: Vec<u16> = "中\u{200B}".encode_utf16().collect();
        let t = composed(&text, 2, &comp);
        assert_eq!(t.len(), text.len() + comp.len());
        assert_eq!(t[2..4], comp[..]);
        let around = [&t[..2], &t[4..]].concat();
        assert_eq!(around, "a\u{21C4}b\u{237D}c".encode_utf16().collect::<Vec<u16>>());
    }
}
