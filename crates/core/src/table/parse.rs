//! The rules of the format, on raw bytes.
//!
//! A quote opens a quoted field only at the start of a field, where `""` stands for a
//! quote. Whatever does not fit that is kept as it is written rather than repaired:
//! - text after the closing quote: the whole field is literal, quotes included;
//! - no closing quote (at the end, or within the limit), or a quoted field spanning
//!   lines that does not close cleanly: the opening quote is an ordinary character, so a
//!   stray quote cannot swallow the rows after it.
use super::Cells;
use crate::encoding::Enc;
use memchr::memchr;

pub(super) const QUOTE: u8 = b'"';
/// Stands in the shadow for bytes that mean nothing to the format.
const OTHER: u8 = 0x80;

/// The next delimiter, CR or LF. Fields are short, where a plain loop beats a search
/// set up anew for each of them.
pub(super) fn next_separator(s: &[u8], mark: u8) -> Option<usize> {
    s.iter().position(|&c| c == mark || c == b'\r' || c == b'\n')
}

/// An encoding and a delimiter.
///
/// The rules are applied to a shadow of the text with one byte per code unit, in which a
/// delimiter, quote, CR or LF appears only where the text really has that character. For
/// UTF-8, and for Big5 and GB18030 with a delimiter that no character can contain, the
/// text is its own shadow.
pub(super) struct Format {
    enc: Enc,
    delimiter: Vec<u8>,
    /// The delimiter's byte in the shadow.
    pub mark: u8,
    /// Code units in the delimiter.
    pub width: usize,
    plain: bool,
}

impl Format {
    /// `None` for a delimiter that cannot work: a quote, a line break, NUL, an ASCII
    /// letter or digit, or a character the encoding does not have.
    pub fn new(enc: Enc, delimiter: char) -> Option<Format> {
        if matches!(delimiter, '"' | '\r' | '\n' | '\0') || delimiter.is_ascii_alphanumeric() {
            return None;
        }
        let bytes = enc.encode(delimiter.encode_utf8(&mut [0; 4])).ok()?;
        let ascii = delimiter.is_ascii();
        // Trail bytes of Big5 and GB18030 are 0x40 and above, or digits.
        let plain = enc.unit() == 1 && ascii && (enc == Enc::Utf8 || delimiter < '@');
        let width = bytes.len() / enc.unit();
        Some(Format { enc, delimiter: bytes, mark: if ascii { delimiter as u8 } else { 0x1F }, width, plain })
    }

    pub fn unit(&self) -> usize {
        self.enc.unit()
    }

    /// The shadow of `b` and how many bytes of `b` it covers: all of them when `last`,
    /// otherwise a character that may continue past the end is left for next time.
    pub fn shadow<'a>(&self, b: &'a [u8], last: bool, out: &'a mut Vec<u8>) -> (&'a [u8], usize) {
        if self.plain {
            return (b, b.len());
        }
        out.clear();
        let used = match (self.unit(), self.mark != 0x1F) {
            (1, true) => self.mask_trail_bytes(b, last, out),
            (_, true) => self.narrow_utf16(b, last, out),
            _ => self.by_character(b, last, out),
        };
        (out, used)
    }

    /// Big5 and GB18030 with an ASCII delimiter: the text, its two-byte characters' second
    /// bytes blanked. Longer GB18030 characters hold only digits, which mean nothing here.
    fn mask_trail_bytes(&self, b: &[u8], last: bool, out: &mut Vec<u8>) -> usize {
        out.extend_from_slice(b);
        let mut i = 0;
        loop {
            i += encoding_rs::Encoding::ascii_valid_up_to(&b[i..]);
            if i == b.len() || !last && i + 4 > b.len() {
                break;
            }
            let n = self.enc.char_len(&b[i..]).0;
            if n == 2 {
                out[i + 1] = OTHER;
            }
            i += n;
        }
        out.truncate(i);
        i
    }

    /// UTF-16 with an ASCII delimiter: only ASCII units mean anything, surrogates included.
    fn narrow_utf16(&self, b: &[u8], last: bool, out: &mut Vec<u8>) -> usize {
        let low = (self.enc == Enc::Utf16Be) as usize;
        out.extend(b.chunks_exact(2).map(|u| if u[1 - low] == 0 && u[low] < OTHER { u[low] } else { OTHER }));
        // Half a unit at the very end still belongs to the last field.
        if last && b.len() % 2 == 1 {
            out.push(OTHER);
            return b.len();
        }
        b.len() & !1
    }

    /// A delimiter beyond ASCII has to be matched one character at a time.
    fn by_character(&self, b: &[u8], last: bool, out: &mut Vec<u8>) -> usize {
        let unit = self.unit();
        let mut i = 0;
        while i < b.len() && (last || i + 4 <= b.len()) {
            let n = self.enc.char_len(&b[i..]).0;
            let ch = &b[i..i + n];
            let units = n.div_ceil(unit);
            let ascii = match *ch {
                [c] if unit == 1 && c < OTHER => Some(c),
                [c, 0] if self.enc == Enc::Utf16Le && c < OTHER => Some(c),
                [0, c] if self.enc == Enc::Utf16Be && c < OTHER => Some(c),
                _ => None,
            };
            if ch == self.delimiter {
                out.push(self.mark);
                out.extend(std::iter::repeat_n(OTHER, units - 1));
            } else {
                match ascii {
                    Some(c) if c != self.mark => out.push(c),
                    _ => out.extend(std::iter::repeat_n(OTHER, units)),
                }
            }
            i += n;
        }
        i
    }
}

/// Where a field is in the shadow of its row, and whether quotes were taken off it.
#[derive(Clone, Copy, Default)]
pub(super) struct Span {
    start: usize,
    end: usize,
    quoted: bool,
}

/// Splits the shadow of one row into at most `limit` fields.
pub(super) fn split(f: &Format, s: &[u8], max_quoted: usize, limit: usize, out: &mut Vec<Span>) {
    out.clear();
    let unit = f.unit();
    let mut i = 0;
    while out.len() < limit {
        // Where to look for the delimiter from, when the field is not a quoted one.
        let mut from = i;
        let mut quoted = None;
        if s.get(i) == Some(&QUOTE) {
            from = i + 1;
            let mut j = from;
            while let Some(k) = memchr(QUOTE, &s[j..]) {
                let q = j + k;
                if (q - i) * unit > max_quoted {
                    break;
                }
                match s.get(q + 1) {
                    Some(&QUOTE) => j = q + 2,
                    Some(&c) if c != f.mark && c != b'\r' && c != b'\n' => {
                        from = q + 1;
                        break;
                    }
                    _ => {
                        quoted = Some(q);
                        break;
                    }
                }
            }
        }
        let end = match quoted {
            Some(q) => {
                out.push(Span { start: i + 1, end: q, quoted: true });
                q + 1
            }
            None => {
                let end = next_separator(&s[from..], f.mark).map_or(s.len(), |k| from + k);
                out.push(Span { start: i, end, quoted: false });
                end
            }
        };
        if s.get(end) != Some(&f.mark) {
            break;
        }
        i = end + f.width;
    }
}

/// Appends the value of one field of `row`, whose shadow is `s`.
pub(super) fn value(f: &Format, row: &[u8], s: &[u8], span: Span, cells: &mut Cells) {
    let unit = f.unit();
    let at = |i: usize| (i * unit).min(row.len());
    let mut from = span.start;
    if span.quoted {
        // Each pair of quotes inside stands for one.
        while let Some(k) = memchr(QUOTE, &s[from..span.end]) {
            cells.bytes.extend_from_slice(&row[at(from)..at(from + k + 1)]);
            from += k + 2;
        }
    }
    cells.bytes.extend_from_slice(&row[at(from)..at(span.end)]);
    cells.end_cell();
}
