//! What characters and numbers look like on screen.

use fastedit_core::pieces;
use std::ops::Range;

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
        0x200B..=0x200D | 0x2060..=0x2065 | 0x206A..=0x206F | 0xFFF9..=0xFFFC | 0xFEFF | 0xAD | 0x034F => 0x237D,
        0x115F | 0x1160 | 0x17B4 | 0x17B5 | 0x180E | 0x2800 | 0x3164 | 0xFFA0 => 0x237D,
        c => c,
    }
}
/// Keep every UTF-16 index aligned with the original byte map. Tags and the other
/// invisible supplementary characters get one visible supplementary character
/// (LABEL), never two half-characters.
/// Other pairs with the same high surrogate include ideographic variation
/// selectors. They must reach the shaper intact with their base character.
fn mark(text: &mut [u16], title: bool) {
    let mut i = 0;
    while i < text.len() {
        let invisible = matches!(
            (text[i], text.get(i + 1)),
            (0xdb40, Some(0xdc01 | 0xdc20..=0xdc7f)) | (0xd834, Some(0xdd73..=0xdd7a)) | (0xd82f, Some(0xdca0..=0xdca3))
        );
        if invisible {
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

/// Where a shown row needs telling apart from the file's own text.
#[derive(Default, Debug, PartialEq)]
pub struct Marks {
    /// Runs of units that stand in for something else.
    pub stand_ins: Vec<Range<usize>>,
    /// Spaces that only look like the ordinary one. They keep their own width; the
    /// ideographic space, ordinary in Chinese, is left alone.
    pub spaces: Vec<usize>,
}

fn marked_space(c: u16) -> bool {
    matches!(c, 0xA0 | 0x1680 | 0x2000..=0x200A | 0x202F | 0x205F)
}

pub fn marks(raw: &[u16], shown: &[u16]) -> Marks {
    let mut m = Marks::default();
    // As in `shown`: a long printable row has neither.
    if raw.len() > pieces::WHOLE && pieces::is_simple(raw) {
        return m;
    }
    for (i, (&r, &s)) in raw.iter().zip(shown).enumerate() {
        if r != s {
            match m.stand_ins.last_mut() {
                Some(run) if run.end == i => run.end += 1,
                _ => m.stand_ins.push(i..i + 1),
            }
        } else if marked_space(r) {
            m.spaces.push(i);
        }
    }
    m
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
        0..=32 | 0x3000 => 0,
        c if marked_space(c) => 0,
        0x00D7 | 0x00F7 => 2,
        0x00C0..=0x024F | 0x1E00..=0x1EFF => 1,
        c if c < 128 && ((c as u8).is_ascii_alphanumeric() || c as u8 == b'_') => 1,
        // Keep iteration marks, Suzhou numerals, ideographic zero and the
        // fullwidth low line with their script, even beside punctuation.
        0x3005..=0x3007 | 0x3021..=0x3029 | 0x3031..=0x3035 | 0x3038..=0x303B | 0xFF3F => 3,
        0x2010..=0x2027 | 0x2030..=0x205E | 0x3001..=0x303F
        | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 | 0xFF3B..=0xFF40 | 0xFF5B..=0xFF65 => 2,
        c if c < 128 => 2,
        _ => 3,
    }
}

/// A combining accent belongs to its base even when the base has a
/// different script than its neighbour. Walk each run of marks only once
/// per direction, including when the selected unit is itself a mark.
pub(crate) fn word(text: &[u16], at: usize) -> Range<usize> {
    if at >= text.len() { return text.len()..text.len() }
    let accent = |c| matches!(c, 0x0300..=0x034E | 0x0350..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF);
    let base = |i| text[..=i].iter().rposition(|&c| !accent(c)).unwrap_or(0);
    let mut start = base(at);
    let k = class(text[start]);
    while start > 0 {
        let prev = base(start - 1);
        if class(text[prev]) != k {
            break;
        }
        start = prev;
    }
    let end = text[at..].iter().position(|&c| !accent(c) && class(c) != k).map_or(text.len(), |i| at + i);
    start..end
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
    const KB: u64 = 1 << 10;
    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;
    // One decimal place rounds up within 0.05 of the next whole unit.
    match n {
        0..=1023 => format!("{n} 位元組"),
        _ if n < MB - KB / 20 => format!("{:.1} KB", n as f64 / KB as f64),
        _ if n < GB - MB / 20 => format!("{:.1} MB", n as f64 / MB as f64),
        _ => format!("{:.2} GB", n as f64 / GB as f64),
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
    fn combining_accents_follow_their_base_without_crossing_a_word_boundary() {
        let t: Vec<_> = "e\u{301}te\u{302}\u{301}中\u{301}a×b".encode_utf16().collect();
        for i in 0..6 {
            assert_eq!(word(&t, i), 0..6);
        }
        assert_eq!(word(&t, 6), 6..8);
        assert_eq!(word(&t, 7), 6..8);
        assert_eq!(word(&t, 8), 8..9);
        assert_eq!(word(&t, 9), 9..10);
        assert_eq!(word(&t, 10), 10..11);
    }

    #[test]
    fn marked_spaces_always_separate_words() {
        let spaces: Vec<u16> = [0xa0, 0x1680, 0x202f, 0x205f].into_iter().chain(0x2000..=0x200a).collect();
        assert_eq!(marks(&spaces, &shown(&spaces)).spaces, (0..spaces.len()).collect::<Vec<_>>());
        for space in spaces {
            assert_eq!(class(space), 0, "{space:04x}");
        }
    }

    #[test]
    fn extended_latin_letters_stay_in_words_and_arithmetic_signs_separate_them() {
        for word in ["café", "Müller", "naïve", "Łódź", "Việt", "Ångström"] {
            assert!(word.encode_utf16().all(|c| class(c) == 1), "{word}");
        }
        assert_eq!("a×b÷é".encode_utf16().map(class).collect::<Vec<_>>(), [1, 2, 1, 2, 1]);
    }

    #[test]
    fn common_chinese_punctuation_separates_words_and_iteration_marks_stay_with_them() {
        let classes = |s: &str| s.encode_utf16().map(class).collect::<Vec<_>>();
        assert_eq!(classes("你好“世界”"), [3, 3, 2, 3, 3, 2]);
        for word in ["人々", "二〇二六", "〆切", "甲＿乙", "〡〢〣〤〥〦〧〨〩", "〸〹〺", "人〻", "あ〱〲〳〴〵"] {
            assert!(classes(word).iter().all(|&v| v == 3), "{word}");
        }
        for c in "“”‘’…—［］｛｝～、。！【】「」".encode_utf16() {
            assert_eq!(class(c), 2, "{c:04x}");
        }
        assert_eq!(classes("a_b 1,字"), [1, 1, 1, 0, 1, 2, 3]);
    }

    #[test]
    fn word_at_or_past_the_end_has_no_units() {
        for line in ["", "a", "尾字", "〡〢〣"] {
            let text: Vec<_> = line.encode_utf16().collect();
            let end = text.len();
            assert_eq!(word(&text, end), end..end);
            assert_eq!(word(&text, usize::MAX), end..end);
            if end > 0 {
                assert_eq!(word(&text, end - 1), 0..end);
            }
        }
    }

    #[test]
    fn displayed_size_promotes_only_when_the_rounded_unit_would_reach_1024() {
        assert_eq!(size(1023), "1023 位元組");
        assert_eq!(size(1024), "1.0 KB");
        for (limit, before, after) in [(1 << 20, "1023.9 KB", "1.0 MB"), (1 << 30, "1023.9 MB", "1.00 GB")] {
            let round_up = limit - limit / 1024 / 20;
            assert_eq!(size(round_up - 1), before);
            for n in [round_up, limit - 1, limit, limit + 1] {
                assert_eq!(size(n), after, "{n}");
            }
        }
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
    fn invisible_characters_get_a_visible_stand_in_of_the_same_length() {
        let invisible = (0x206a..=0x206f).chain(0xfff9..=0xfffc).chain(0x1d173..=0x1d17a).chain(0x1bca0..=0x1bca3).chain([0x17b4, 0x17b5, 0x2800]);
        for value in invisible {
            let original = char::from_u32(value).unwrap().to_string();
            let text = original.encode_utf16().collect::<Vec<_>>();
            let display = shown(&text);
            assert_eq!(display.len(), text.len(), "{value:x}");
            let expected = if text.len() == 1 { "\u{237d}" } else { "\u{1f3f7}" };
            assert_eq!(String::from_utf16(&display).unwrap(), expected, "{value:x}");
        }
        // Neighbours of the new ranges are left as they are.
        for other in "\u{2070}\u{fffd}\u{1d172}\u{1d17b}\u{1bca4}\u{2801}".chars() {
            assert_eq!(plain(&other.to_string()), other.to_string());
        }
    }

    #[test]
    fn a_long_otherwise_plain_row_keeps_every_special_space() {
        for space in [0xa0, 0x1680, 0x2000, 0x200a, 0x202f, 0x205f] {
            let mut text = vec![0x4e00; 65_538];
            text[0] = space;
            text[32_768] = space;
            text[65_537] = space;
            let displayed = shown(&text);
            assert_eq!(text, displayed);
            let found = marks(&text, &displayed);
            assert_eq!(found.spaces, [0, 32_768, 65_537]);
            assert!(found.stand_ins.is_empty());
        }
    }

    #[test]
    fn stand_ins_and_look_alike_spaces_are_told_apart_without_changing_widths() {
        // A real symbol for NUL, then a NUL, a tag, and every look-alike space.
        let text: Vec<u16> = "\u{2400}\0\u{e0001}a\t\u{a0}\u{1680}\u{2000}\u{200a}\u{202f}\u{205f}\u{3000} ".encode_utf16().collect();
        let display = shown(&text);
        let found = marks(&text, &display);
        assert_eq!(found.stand_ins.len(), 1);
        assert_eq!(found.stand_ins[0], 1..4);
        assert_eq!(found.spaces, (6..12).collect::<Vec<_>>());
        assert_eq!(display[6..], text[6..]);
        let long = vec![b'a' as u16; pieces::WHOLE + 1];
        assert_eq!(marks(&long, &shown(&long)), Marks::default());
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
