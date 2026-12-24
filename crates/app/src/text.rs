//! What characters and numbers look like on screen.

/// Characters that are invisible, or that make text read differently from what it is,
/// are shown as a visible mark.
pub fn stand_in(c: u16) -> u16 {
    match c {
        9 => 9,
        0..=31 => 0x2400 + c,
        127 => 0x2421,
        0x2028 | 0x2029 | 0x85 => 0x2424,
        0x80..=0x9F => 0x2426,
        0x202A..=0x202E | 0x2066..=0x2069 | 0x200E | 0x200F | 0x061C => 0x21C4,
        0x200B..=0x200D | 0x2060..=0x2065 | 0xFEFF | 0xAD | 0x034F | 0x115F | 0x1160 | 0x180E | 0x3164 | 0xFFA0 => 0x237D,
        // Half of an invisible tag character.
        0xDB40 => 0x237D,
        c => c,
    }
}
/// A row's text while composing at `at`: stand-ins around the composed text.
pub fn composed(text: &[u16], at: usize, comp: &[u16]) -> Vec<u16> {
    let mut t: Vec<u16> = text.iter().map(|&c| stand_in(c)).collect();
    t.splice(at..at, comp.iter().copied());
    t
}
/// For file names in titles and questions.
pub fn plain(s: &str) -> String {
    let t: Vec<u16> = s.encode_utf16().map(|c| if c == 9 { 0x2409 } else { stand_in(c) }).collect();
    String::from_utf16_lossy(&t)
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
