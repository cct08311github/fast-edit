//! Writing rows out again, and as SQL values. The caller owns the destination.
use super::parse::{Format, QUOTE};
use super::{decode, decode_checked, Cells, Job, Rows, TableSource};
use crate::encoding::Enc;
use std::io::{self, Write};

/// Rows between looks at cancel.
const STEP: usize = 1024;
const BUFFER: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub struct Export<'a> {
    /// The columns and their order; every field of each row without it.
    pub cols: Option<&'a [usize]>,
    /// Written first.
    pub header: Option<&'a Cells>,
    pub delimiter: char,
    /// For a file meant for a spreadsheet: a cell starting with `=`, `+`, `-`, `@`, Tab
    /// or CR, other than a negative number, gets a `'` in front. This changes it.
    pub guard_formulas: bool,
    /// Start with a byte order mark.
    pub bom: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Exported {
    /// Data rows written.
    pub rows: u64,
    /// Cells changed by `guard_formulas`, those of the header included.
    pub guarded: u64,
}

/// Whether a spreadsheet would take the cell for a formula. A number that is merely
/// negative (`-12`, `-1,234.50`) does not count.
fn formula(text: &str) -> bool {
    match text.as_bytes() {
        [b'=' | b'+' | b'@' | b'\t' | b'\r', ..] => true,
        [b'-', rest @ ..] => {
            let number = rest.iter().any(u8::is_ascii_digit)
                && rest.iter().all(|&c| c.is_ascii_digit() || c == b',' || c == b'.')
                && rest.iter().filter(|&&c| c == b'.').count() <= 1;
            !number
        }
        _ => false,
    }
}

struct Writer {
    format: Format,
    enc: Enc,
    delimiter: Vec<u8>,
    quote: Vec<u8>,
    newline: Vec<u8>,
    guard: Vec<u8>,
    line: Vec<u8>,
    cell: Vec<u8>,
    shadow: Vec<u8>,
}

impl Writer {
    /// Appends one row to `line`; returns how many cells were guarded. `bare_start`:
    /// the row begins a file that has no byte order mark.
    fn row(&mut self, cells: &Cells, guard: bool, bare_start: bool) -> u64 {
        let mut guarded = 0;
        for (i, raw) in cells.iter().enumerate() {
            if i > 0 {
                self.line.extend_from_slice(&self.delimiter);
            }
            self.cell.clear();
            if guard && formula(&decode(self.enc, raw)) {
                self.cell.extend_from_slice(&self.guard);
                guarded += 1;
            }
            self.cell.extend_from_slice(raw);
            let (s, _) = self.format.shadow(&self.cell, true, &mut self.shadow);
            let special = s.iter().any(|&c| matches!(c, QUOTE | b'\r' | b'\n') || c == self.format.mark);
            // Text that opens like a byte order mark would be taken for one.
            let like_bom = bare_start && i == 0 && self.enc.bom(&self.cell) > 0;
            if !special && !like_bom {
                self.line.extend_from_slice(&self.cell);
                continue;
            }
            self.line.extend_from_slice(&self.quote);
            let unit = self.format.unit();
            let mut from = 0;
            for (k, _) in s.iter().enumerate().filter(|(_, &c)| c == QUOTE) {
                let after = ((k + 1) * unit).min(self.cell.len());
                self.line.extend_from_slice(&self.cell[from..after]);
                self.line.extend_from_slice(&self.quote);
                from = after;
            }
            self.line.extend_from_slice(&self.cell[from..]);
            self.line.extend_from_slice(&self.quote);
        }
        self.line.extend_from_slice(&self.newline);
        guarded
    }
}

/// Writes rows as delimited text in the source's encoding, each value byte for byte as it
/// is unless guarded, quoted only when it must be, lines ending in CR LF.
///
/// Fails with `InvalidData` at a row too long to read, rather than leaving it out.
/// `None` if cancelled; what was written by then is incomplete, as it is after an error.
pub fn export(
    source: &dyn TableSource,
    rows: Rows,
    options: &Export,
    out: &mut dyn Write,
    job: &Job,
) -> io::Result<Option<Exported>> {
    let enc = source.encoding();
    let format = Format::new(enc, options.delimiter)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "this character cannot be the delimiter"))?;
    let encode = |s: &str| enc.encode(s).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let mut w = Writer {
        format,
        enc,
        delimiter: encode(options.delimiter.encode_utf8(&mut [0; 4]))?,
        quote: encode("\"")?,
        newline: encode("\r\n")?,
        guard: encode("'")?,
        line: Vec::new(),
        cell: Vec::new(),
        shadow: Vec::new(),
    };
    let mut done = Exported::default();
    if options.bom {
        w.line.extend_from_slice(match enc {
            Enc::Utf8 => &[0xEF, 0xBB, 0xBF],
            Enc::Utf16Le => &[0xFF, 0xFE],
            Enc::Utf16Be => &[0xFE, 0xFF],
            _ => &[],
        });
    }
    let mut start = !options.bom;
    if let Some(h) = options.header {
        done.guarded += w.row(h, options.guard_formulas, start);
        start = false;
    }
    let mut at = 0;
    while at < rows.len() {
        if job.cancelled() {
            return Ok(None);
        }
        let end = (at + STEP).min(rows.len());
        let (mut failed, mut long) = (None, None);
        source.visit(rows.slice(at..end), options.cols, &mut |row, cells| {
            let Some(c) = cells else {
                long = Some(row);
                return false;
            };
            done.guarded += w.row(c, options.guard_formulas, start);
            start = false;
            done.rows += 1;
            if w.line.len() >= BUFFER {
                failed = out.write_all(&w.line).err();
                w.line.clear();
            }
            failed.is_none()
        })?;
        if let Some(e) = failed {
            return Err(e);
        }
        if let Some(row) = long {
            let what = format!("row {} is too long to export", row + 1);
            return Err(io::Error::new(io::ErrorKind::InvalidData, what));
        }
        at = end;
        (job.progress)(at);
    }
    out.write_all(&w.line)?;
    out.flush()?;
    Ok(Some(done))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct SqlLists {
    pub values: u64,
    pub batches: u64,
}

/// Writes one column as parenthesised lists of quoted strings for `IN`, at most `batch`
/// values each (Oracle takes 1,000), one list to a line, in UTF-8. A blank cell is written
/// as `blank`, as it stands (`NULL`, `''`); everything else is quoted, so leading zeros
/// and long numbers stay, with `'` doubled. Backslashes are not escaped.
///
/// Fails with `InvalidData` rather than write a value that could not be read exactly.
/// `None` if cancelled.
pub fn sql_lists(
    source: &dyn TableSource,
    rows: Rows,
    col: usize,
    blank: &str,
    batch: usize,
    out: &mut dyn Write,
    job: &Job,
) -> io::Result<Option<SqlLists>> {
    let batch = batch.max(1) as u64;
    let enc = source.encoding();
    let mut done = SqlLists::default();
    let mut text = String::new();
    let mut at = 0;
    while at < rows.len() {
        if job.cancelled() {
            return Ok(None);
        }
        let end = (at + STEP).min(rows.len());
        let mut bad = None;
        source.visit(rows.slice(at..end), Some(&[col]), &mut |row, cells| {
            let Some((value, true)) = cells.map(|c| decode_checked(enc, c.get(0))) else {
                bad = Some(row);
                return false;
            };
            if done.values % batch == 0 {
                text.push_str(if done.values == 0 { "(" } else { ")\n(" });
                done.batches += 1;
            } else {
                text.push(',');
            }
            done.values += 1;
            if value.trim_ascii().is_empty() {
                text.push_str(blank);
            } else {
                text.push('\'');
                for (i, piece) in value.split('\'').enumerate() {
                    if i > 0 {
                        text.push_str("''");
                    }
                    text.push_str(piece);
                }
                text.push('\'');
            }
            true
        })?;
        if let Some(row) = bad {
            let what = format!("row {} cannot be read exactly", row + 1);
            return Err(io::Error::new(io::ErrorKind::InvalidData, what));
        }
        out.write_all(text.as_bytes())?;
        text.clear();
        at = end;
        (job.progress)(at);
    }
    if done.values > 0 {
        out.write_all(b")\n")?;
    }
    out.flush()?;
    Ok(Some(done))
}
