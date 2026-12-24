//! Delimited text as a table. Nothing here copies or changes the document: rows are
//! found by their offsets, and filtering, sorting and the like answer with row numbers.
//!
//! Cells are handed around as bytes in the source's encoding, so that a value is never
//! altered by being read; they are decoded only to be compared or shown.
mod index;
mod parse;

pub use index::{Indexed, Limits, RowFlags, Table};

use crate::encoding::Enc;
use std::borrow::Cow;
use std::io;
use std::ops::Range;

/// Anything with rows of cells: delimited text here, spreadsheets later.
pub trait TableSource: Sync {
    /// Rows of data, the header not counted.
    fn rows(&self) -> usize;
    /// The widest row.
    fn columns(&self) -> usize;
    /// Of the bytes in the cells.
    fn encoding(&self) -> Enc;
    /// Calls `f` for each of `rows`, in that order, until it returns false. The cells are
    /// those of `cols`, in that order, with a missing one empty; without `cols` they are
    /// every field the row has. `None` in place of the cells: the row is too long to read.
    fn visit(&self, rows: Rows, cols: Option<&[usize]>, f: &mut dyn FnMut(usize, Option<&Cells>) -> bool) -> io::Result<()>;

    /// One cell as text. Fails for a row that is too long to read.
    fn text(&self, row: usize, col: usize) -> io::Result<String> {
        let mut out = None;
        self.visit(Rows::Range(row..row.saturating_add(1)), Some(&[col]), &mut |_, cells| {
            out = cells.map(|c| decode(self.encoding(), c.get(0)).into_owned());
            true
        })?;
        out.ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "no such row, or too long to read"))
    }
}

/// The cells of one row.
#[derive(Clone, Default)]
pub struct Cells {
    bytes: Vec<u8>,
    ends: Vec<usize>,
}
impl Cells {
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn get(&self, i: usize) -> &[u8] {
        let start = if i == 0 { 0 } else { self.ends[i - 1] };
        &self.bytes[start..self.ends[i]]
    }
    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        (0..self.len()).map(|i| self.get(i))
    }
    pub fn clear(&mut self) {
        self.bytes.clear();
        self.ends.clear();
    }
    pub fn push(&mut self, cell: &[u8]) {
        self.bytes.extend_from_slice(cell);
        self.end_cell();
    }
    /// For a cell built from several pieces written to `bytes`.
    fn end_cell(&mut self) {
        self.ends.push(self.bytes.len());
    }
}

/// Which rows, and in what order.
#[derive(Clone)]
pub enum Rows<'a> {
    Range(Range<usize>),
    List(&'a [u32]),
}
impl<'a> Rows<'a> {
    pub fn len(&self) -> usize {
        match self {
            Rows::Range(r) => r.len(),
            Rows::List(l) => l.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The row at position `i`.
    pub fn get(&self, i: usize) -> usize {
        match self {
            Rows::Range(r) => r.start + i,
            Rows::List(l) => l[i] as usize,
        }
    }
}

/// Text of a cell. Bytes the encoding cannot read become U+FFFD.
pub fn decode(enc: Enc, b: &[u8]) -> Cow<'_, str> {
    decode_checked(enc, b).0
}

/// The text, and whether every byte could be read.
fn decode_checked(enc: Enc, b: &[u8]) -> (Cow<'_, str>, bool) {
    let rs = match enc {
        Enc::Utf8 => {
            return match std::str::from_utf8(b) {
                Ok(s) => (Cow::Borrowed(s), true),
                Err(_) => (String::from_utf8_lossy(b), false),
            }
        }
        Enc::Big5 => encoding_rs::BIG5,
        Enc::Gb18030 => encoding_rs::GB18030,
        Enc::Utf16Le => encoding_rs::UTF_16LE,
        Enc::Utf16Be => encoding_rs::UTF_16BE,
    };
    let (text, bad) = rs.decode_without_bom_handling(b);
    (text, !bad)
}
