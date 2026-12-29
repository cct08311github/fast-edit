//! Where the tabs go and what is written on them. Widths come from the caller, who knows
//! the font.
use std::ops::Range;

/// Rows shown at once; further ones are scrolled to.
pub const MAX_ROWS: usize = 5;

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Place {
    pub row: usize,
    pub x: f32,
    pub width: f32,
}

/// Fills rows from left to right. A tab wider than a whole row is narrowed to it.
pub fn layout(widths: &[f32], available: f32) -> Vec<Place> {
    let available = available.max(1.0);
    let (mut row, mut x) = (0, 0.0);
    widths
        .iter()
        .map(|&w| {
            let width = w.min(available);
            if x > 0.0 && x + width > available {
                (row, x) = (row + 1, 0.0);
            }
            let place = Place { row, x, width };
            x += width;
            place
        })
        .collect()
}

pub fn rows(places: &[Place]) -> usize {
    places.last().map_or(0, |p| p.row + 1)
}
/// How many rows to show where `height` is left for tabs and text together: tabs get
/// about two fifths of it, at least one row and at most `MAX_ROWS`.
pub fn rows_for(height: f32, row: f32) -> usize {
    ((height * 0.4 / row).max(0.0) as usize).clamp(1, MAX_ROWS)
}
/// The first row shown, kept within what there is.
pub fn clamp_scroll(first: usize, rows: usize, shown: usize) -> usize {
    first.min(rows.saturating_sub(shown))
}
/// The first row to show so that `row` can be seen, moving as little as possible.
pub fn reveal(first: usize, row: usize, rows: usize, shown: usize) -> usize {
    let first = first.min(row).max((row + 1).saturating_sub(shown));
    clamp_scroll(first, rows, shown)
}

/// A button held down on something. It acts only if let go on the same thing, and not at
/// all if the hold was lost.
#[derive(Clone, Copy, Debug)]
pub struct Press<T>(Option<T>);
impl<T> Default for Press<T> {
    fn default() -> Self {
        Press(None)
    }
}
impl<T: Copy + PartialEq> Press<T> {
    pub fn down(&mut self, on: Option<T>) {
        self.0 = on;
    }
    pub fn lost(&mut self) {
        self.0 = None;
    }
    pub fn held(&self) -> Option<T> {
        self.0
    }
    /// What was both pressed and let go on.
    pub fn up(&mut self, on: Option<T>) -> Option<T> {
        self.0.take().filter(|&p| Some(p) == on)
    }
}

/// Whether a character belongs to the one before it, so that no cut may part them.
fn joins(c: char) -> bool {
    // Include combining and spacing marks from all scripts, and the vowel
    // and trailing jamo of decomposed Hangul syllables.
    static MARK: std::sync::LazyLock<regex::Regex> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"\p{M}").unwrap());
    if c.is_ascii() {
        return false;
    }
    matches!(c as u32,
        0x1160..=0x11FF | 0xD7B0..=0xD7FB |
        0x0300..=0x036F | 0x0483..=0x0489 | 0x0591..=0x05C7 | 0x0610..=0x061A | 0x064B..=0x065F | 0x0900..=0x0903 | 0x093A..=0x094F |
        0x0E31 | 0x0E34..=0x0E3A | 0x0E47..=0x0E4E | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x200C | 0x200D | 0x20D0..=0x20FF |
        0x302A..=0x302F | 0x3099 | 0x309A | 0xFE00..=0xFE0F | 0xFE20..=0xFE2F | 0x1F3FB..=0x1F3FF | 0xE0020..=0xE007F | 0xE0100..=0xE01EF)
        || MARK.is_match(c.encode_utf8(&mut [0; 4]))
}
/// What a person sees as single characters. Covers accents, variation selectors and the
/// joined forms of emoji and flags.
pub fn clusters(s: &str) -> Vec<&str> {
    let flag = |c: char| ('\u{1F1E6}'..='\u{1F1FF}').contains(&c);
    let mut starts = vec![];
    let (mut before, mut flags) = (None::<char>, 0);
    for (i, c) in s.char_indices() {
        let held = before.is_some_and(|p| joins(c) || p == '\u{200D}' || (flag(c) && flags % 2 == 1));
        if !held {
            starts.push(i);
        }
        flags = if flag(c) { flags + 1 } else { 0 };
        before = Some(c);
    }
    starts.iter().enumerate().map(|(k, &i)| &s[i..*starts.get(k + 1).unwrap_or(&s.len())]).collect()
}

/// `name` if it fits, else its start and end around an ellipsis: files are told apart at
/// both, by what they are and by their date or number and type.
pub fn elide(name: &str, max: f32, measure: &impl Fn(&str) -> f32) -> String {
    if measure(name) <= max {
        return name.to_string();
    }
    let all = clusters(name);
    let cut = |keep: usize| {
        let (head, tail) = (keep / 2, keep - keep / 2);
        format!("{}…{}", all[..head].concat(), all[all.len() - tail..].concat())
    };
    // The most that fits, found by halving.
    let (mut fits, mut too_many) = (0, all.len());
    while fits + 1 < too_many {
        let middle = (fits + too_many) / 2;
        if measure(&cut(middle)) <= max {
            fits = middle;
        } else {
            too_many = middle;
        }
    }
    cut(fits)
}

/// What stands between a name and the folder that tells it apart.
const BETWEEN: &str = " · ";

/// A tab's text: the name, then the folder if the name alone is not enough. The folder
/// gets at most two fifths of the room unless the name leaves more.
pub fn label(name: &str, folder: Option<&str>, max: f32, measure: &impl Fn(&str) -> f32) -> String {
    let Some(folder) = folder else { return elide(name, max, measure) };
    let spare = max - measure(name) - measure(BETWEEN);
    let folder = elide(folder, spare.max(max * 0.4), measure);
    let rest = max - measure(&folder) - measure(BETWEEN);
    if rest < measure("…") {
        return elide(name, max, measure);
    }
    format!("{}{BETWEEN}{folder}", elide(name, rest, measure))
}

/// For each file that shares its name with another, the nearest part of its folder that
/// tells it from those. Paths are Windows ones; `None` is an unnamed document.
pub fn folders(paths: &[Option<&str>]) -> Vec<Option<String>> {
    let split: Vec<Vec<&str>> = paths.iter().map(|p| p.map_or(vec![], |p| p.split(['\\', '/']).filter(|s| !s.is_empty()).collect())).collect();
    let mut by_name: std::collections::HashMap<String, Vec<usize>> = Default::default();
    for (i, parts) in split.iter().enumerate() {
        if let Some(name) = parts.last() {
            by_name.entry(name.to_lowercase()).or_default().push(i);
        }
    }
    let mut found = vec![None; paths.len()];
    for same in by_name.values().filter(|v| v.len() > 1) {
        let folder = |i: usize| &split[i][..split[i].len() - 1];
        let tail = |i: usize, depth: usize| {
            let f = folder(i);
            f[f.len().saturating_sub(depth)..].join("\\")
        };
        let deepest = same.iter().map(|&i| folder(i).len()).max().unwrap_or(0);
        // How many have each ending, one depth at a time, until each is alone.
        let mut left = same.clone();
        for depth in 1..=deepest {
            let mut count: std::collections::HashMap<String, usize> = Default::default();
            for &i in same {
                *count.entry(tail(i, depth).to_lowercase()).or_default() += 1;
            }
            left.retain(|&i| {
                let text = tail(i, depth);
                let alone = count[&text.to_lowercase()] == 1;
                if alone || depth == deepest {
                    found[i] = Some(text).filter(|t| !t.is_empty());
                }
                !alone
            });
        }
    }
    found
}

/// A place between tabs where a dragged one can be put.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Gap {
    /// Before the tab now at this place; one past the last is the end.
    pub index: usize,
    /// Where its mark is drawn.
    pub row: usize,
    pub x: f32,
}

/// The gap nearest to `x` in `row`, among those from before the first tab of `zone` to
/// after its last. The end of a row and the start of the next are one place, shown in
/// the row the pointer is in.
pub fn gap(places: &[Place], row: usize, x: f32, zone: Range<usize>) -> Gap {
    let row = row.min(rows(places).saturating_sub(1));
    let first = places.partition_point(|p| p.row < row);
    let past = places.partition_point(|p| p.row <= row);
    let near = first + places[first..past].iter().take_while(|p| p.x + p.width / 2.0 <= x).count();
    // A close can shorten the row or remove the entire zone during a drag.
    let end = zone.end.min(places.len());
    let zone = zone.start.min(end)..end;
    let index = near.clamp(zone.start, zone.end);
    let start = |p: &Place| Gap { index, row: p.row, x: p.x };
    let end = |p: &Place| Gap { index, row: p.row, x: p.x + p.width };
    match places.get(index) {
        Some(p) if (first..past).contains(&index) => start(p),
        _ if index == past && index > first => end(&places[index - 1]),
        // Held back by the zone to another row.
        Some(p) if index == zone.start => start(p),
        _ => index.checked_sub(1).map_or(Gap { index, row: 0, x: 0.0 }, |i| end(&places[i])),
    }
}

/// Where the tab at `from` ends up when put into the gap at `gap`.
pub fn dropped(from: usize, gap: usize) -> usize {
    gap - (gap > from) as usize
}

/// Which way to scroll for a pointer at `at` along an edge of a band `length` long:
/// -1 near or before its start, 1 near or past its end.
pub fn edge(at: f32, length: f32, near: f32) -> i64 {
    if at < near.min(length / 2.0) {
        -1
    } else {
        (at >= length - near.min(length / 2.0)) as i64
    }
}

/// The sideways scroll of a single row `total` long of which `view` shows.
pub fn clamp_offset(offset: f32, total: f32, view: f32) -> f32 {
    offset.min(total - view).max(0.0)
}
/// The scroll that shows what lies at `x`, `width` wide, moving as little as possible.
/// Its start matters most, should it not fit.
pub fn reveal_offset(offset: f32, x: f32, width: f32, total: f32, view: f32) -> f32 {
    clamp_offset(offset.max(x + width - view).min(x), total, view)
}

/// Text as a menu takes it: cut in the middle to `most` characters, and with `&`, which
/// would underline the next one, doubled.
pub fn menu_text(s: &str, most: usize) -> String {
    elide(s, most as f32, &|s| s.chars().count() as f32).replace('&', "&&")
}
