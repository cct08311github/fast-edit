//! Where each row starts. One pass over the document, which can be read from while it
//! runs; a row is split into fields only when somebody asks for it.
use super::parse::{next_separator, split, value, Format, Span, QUOTE};
use super::{Cells, Rows, TableSource};
use crate::encoding::Enc;
use crate::tree::Snapshot;
use memchr::memchr3;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, RwLock};

/// Rows per block of the index, so that growing it never moves what is there.
const BLOCK: usize = 1 << 16;
/// Bytes read ahead when rows are asked for one after another.
const WINDOW: u64 = 256 * 1024;
/// Low bits of an entry hold the flags, the rest the offset of the row.
const SHIFT: u32 = 4;

#[derive(Clone, Copy)]
pub struct Limits {
    /// Rows indexed, the header included, at 8 bytes each. Rows past this are left out,
    /// and `build` says so.
    pub max_rows: usize,
    /// Longest quoted field, in bytes. A quote not closed within it is taken literally.
    pub max_quoted: usize,
    /// Longest row that is split into cells, in bytes.
    pub max_row: usize,
    /// Bytes indexed at a time: between looks at cancel, and between publishing rows.
    /// The rows found do not depend on it.
    pub chunk: usize,
}
impl Default for Limits {
    fn default() -> Limits {
        let max_row = 64 * 1024 * 1024;
        Limits { max_rows: 40_000_000, max_quoted: 1024 * 1024, max_row, chunk: 1024 * 1024 }
    }
}

/// What is wrong with a row. It is kept all the same.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct RowFlags(pub u8);
impl RowFlags {
    /// Not as many fields as the first row.
    pub const RAGGED: u8 = 1;
    /// Text after a closing quote.
    pub const BAD_QUOTE: u8 = 2;
    /// A quote that was never closed, taken literally.
    pub const UNCLOSED: u8 = 4;
    /// Longer than `Limits::max_row`: its cells are not read.
    pub const TOO_LONG: u8 = 8;
    pub fn has(self, flag: u8) -> bool {
        self.0 & flag != 0
    }
}

/// How indexing ended.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Indexed {
    Complete,
    /// Only the first `max_rows` rows are in the table.
    RowLimit,
    Cancelled,
}

#[derive(Default)]
struct Index {
    blocks: Vec<Vec<u64>>,
    rows: usize,
    /// End of the last row, its line break included.
    end: u64,
    /// Fields in the first row, and in the widest one.
    first: usize,
    widest: usize,
    flagged: usize,
}
impl Index {
    fn entry(&self, i: usize) -> u64 {
        self.blocks[i / BLOCK][i % BLOCK]
    }
    fn push(&mut self, start: u64, flags: u8) {
        if self.rows % BLOCK == 0 {
            self.blocks.push(Vec::with_capacity(BLOCK));
        }
        if let Some(b) = self.blocks.last_mut() {
            b.push(start << SHIFT | flags as u64);
        }
        self.rows += 1;
        self.flagged += (flags != 0) as usize;
    }
    /// Start, end and flags of a row.
    fn row(&self, i: usize) -> (u64, u64, RowFlags) {
        let e = self.entry(i);
        let end = if i + 1 < self.rows { self.entry(i + 1) >> SHIFT } else { self.end };
        (e >> SHIFT, end, RowFlags((e & ((1 << SHIFT) - 1)) as u8))
    }
}

#[derive(Clone, Copy)]
enum State {
    FieldStart,
    Unquoted,
    Quoted,
    /// Just after a quote inside a quoted field.
    Quote,
    AfterCr,
}

struct Scan {
    state: State,
    row: u64,
    fields: usize,
    flags: u8,
    /// Of the quoted field being read.
    quote_at: u64,
    lines: bool,
    /// Rows found and not yet published: start and flags.
    found: Vec<(u64, u8)>,
    end: u64,
    first: usize,
    widest: usize,
    rows: usize,
}

impl Scan {
    fn end_row(&mut self, end: u64, limits: &Limits) {
        if self.first == 0 {
            self.first = self.fields;
        }
        self.widest = self.widest.max(self.fields);
        let mut flags = self.flags;
        if self.fields != self.first {
            flags |= RowFlags::RAGGED;
        }
        if end - self.row > limits.max_row as u64 {
            flags |= RowFlags::TOO_LONG;
        }
        self.found.push((self.row, flags));
        self.rows += 1;
        (self.row, self.end, self.fields, self.flags) = (end, end, 1, 0);
    }

    /// Reads the shadow of the text at `base`. Returns where to go on from if that is
    /// before `base`; stops early once there are as many rows as allowed.
    fn run(&mut self, f: &Format, s: &[u8], base: u64, limits: &Limits) -> Option<u64> {
        let unit = f.unit() as u64;
        let off = |i: usize| base + i as u64 * unit;
        let mut i = 0;
        while i < s.len() && self.rows < limits.max_rows {
            let c = s[i];
            match self.state {
                State::AfterCr => {
                    i += (c == b'\n') as usize;
                    self.end_row(off(i), limits);
                    self.state = State::FieldStart;
                }
                State::FieldStart if c == QUOTE => {
                    (self.state, self.quote_at, self.lines) = (State::Quoted, off(i), false);
                    i += 1;
                }
                State::FieldStart => self.state = State::Unquoted,
                State::Unquoted => match next_separator(&s[i..], f.mark) {
                    None => i = s.len(),
                    Some(k) => {
                        i += k;
                        i += self.separator(f, s[i], off(i + 1), limits);
                    }
                },
                State::Quoted => {
                    let k = memchr3(QUOTE, b'\r', b'\n', &s[i..]);
                    i = k.map_or(s.len(), |k| i + k);
                    if off(i) - self.quote_at > limits.max_quoted as u64 {
                        let back = self.literal();
                        if back < base {
                            return Some(back);
                        }
                        i = ((back - base) / unit) as usize;
                    } else if k.is_some() {
                        if s[i] == QUOTE {
                            self.state = State::Quote;
                        } else {
                            self.lines = true;
                        }
                        i += 1;
                    }
                }
                State::Quote if c == QUOTE => {
                    self.state = State::Quoted;
                    i += 1;
                }
                State::Quote if c == f.mark || c == b'\r' || c == b'\n' => i += self.separator(f, c, off(i + 1), limits),
                State::Quote if self.lines => {
                    let back = self.literal();
                    if back < base {
                        return Some(back);
                    }
                    i = ((back - base) / unit) as usize;
                }
                State::Quote => {
                    self.flags |= RowFlags::BAD_QUOTE;
                    self.state = State::Unquoted;
                }
            }
        }
        None
    }

    /// At a delimiter or line break. Returns the units it takes.
    fn separator(&mut self, f: &Format, c: u8, after: u64, limits: &Limits) -> usize {
        match c {
            b'\r' => self.state = State::AfterCr,
            b'\n' => {
                self.end_row(after, limits);
                self.state = State::FieldStart;
            }
            _ => {
                self.fields += 1;
                self.state = State::FieldStart;
                return f.width;
            }
        }
        1
    }

    /// Takes the open quote literally and returns where to read on from.
    fn literal(&mut self) -> u64 {
        self.flags |= RowFlags::UNCLOSED;
        self.state = State::Unquoted;
        // Reading on from the quote itself or just past it comes to the same.
        self.quote_at
    }
}

pub struct Table {
    snap: Snapshot,
    format: Format,
    header: bool,
    bom: u64,
    limits: Limits,
    index: RwLock<Index>,
    building: Mutex<()>,
}

impl Table {
    /// Nothing is read yet but the byte order mark; call `build` from a background
    /// thread. `InvalidInput` for a delimiter that cannot work.
    pub fn new(snap: Snapshot, delimiter: char, header: bool, limits: Limits) -> io::Result<Table> {
        let format = Format::new(snap.enc, delimiter)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "this character cannot be the delimiter"))?;
        let mut head = Vec::new();
        snap.read_into(0, snap.len().min(3), &mut head)?;
        let bom = snap.enc.bom(&head) as u64;
        Ok(Table { snap, format, header, bom, limits, index: RwLock::new(Index::default()), building: Mutex::new(()) })
    }

    /// Finds the rows. Those found so far can be read while this runs. `progress` is
    /// told the number of bytes done.
    pub fn build(&self, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> io::Result<Indexed> {
        self.scan(self.snap.len(), cancel, progress)
    }

    /// Like `build`, but gives up past `stop`: a row not finished by then is left out.
    pub(super) fn scan(&self, stop: u64, cancel: &AtomicBool, progress: &dyn Fn(u64)) -> io::Result<Indexed> {
        let _one = self.building.lock().unwrap();
        *self.index.write().unwrap() = Index::default();
        let (len, unit) = (self.snap.len(), self.format.unit() as u64);
        let stop = stop.min(len);
        let mut scan = Scan {
            state: State::FieldStart,
            row: self.bom,
            fields: 1,
            flags: 0,
            quote_at: 0,
            lines: false,
            found: Vec::new(),
            end: self.bom,
            first: 0,
            widest: 0,
            rows: 0,
        };
        let (mut at, mut buf, mut shadow) = (self.bom.min(len), Vec::new(), Vec::new());
        let ended = loop {
            if cancel.load(Ordering::Relaxed) {
                break Indexed::Cancelled;
            }
            if scan.rows >= self.limits.max_rows {
                // Rows that fill the limit exactly leave nothing out.
                break if scan.end < len { Indexed::RowLimit } else { Indexed::Complete };
            }
            if at < stop {
                // Room for the longest character, which `shadow` may hold back.
                let n = (stop - at).min(self.limits.chunk.max(16) as u64);
                self.snap.read_into(at, at + n, &mut buf)?;
                let (s, used) = self.format.shadow(&buf, at + n == stop, &mut shadow);
                at = match scan.run(&self.format, s, at, &self.limits) {
                    // Past the quote that turned out to be an ordinary character.
                    Some(quote) => quote + unit,
                    None => (at + used as u64).min(stop),
                };
                self.publish(&mut scan);
                progress(at);
                continue;
            } else if stop < len {
                break Indexed::Complete;
            } else if matches!(scan.state, State::Quoted) {
                at = scan.literal() + unit;
                continue;
            } else {
                if scan.row < len {
                    scan.end_row(len, &self.limits);
                }
                self.publish(&mut scan);
                break Indexed::Complete;
            }
        };
        Ok(ended)
    }

    fn publish(&self, scan: &mut Scan) {
        let mut ix = self.index.write().unwrap();
        for (start, flags) in scan.found.drain(..) {
            ix.push(start, flags);
        }
        (ix.end, ix.first, ix.widest) = (scan.end, scan.first, scan.widest);
    }

    fn skipped(&self) -> usize {
        self.header as usize
    }
    pub fn has_header(&self) -> bool {
        self.header
    }
    /// Whether the first row names the columns. Needs no new index.
    pub fn set_header(&mut self, header: bool) {
        self.header = header;
    }
    /// Whether the document starts with a byte order mark.
    pub fn has_bom(&self) -> bool {
        self.bom > 0
    }
    /// Fields in the first row, which the others are measured against.
    pub fn expected_columns(&self) -> usize {
        self.index.read().unwrap().first
    }
    /// Rows with any flag, the header included.
    pub fn flagged_rows(&self) -> usize {
        self.index.read().unwrap().flagged
    }
    /// Flags of a data row.
    pub fn flags(&self, row: usize) -> RowFlags {
        let ix = self.index.read().unwrap();
        let i = row.saturating_add(self.skipped());
        if i < ix.rows { ix.row(i).2 } else { RowFlags::default() }
    }

    /// The names of `cols` (all of them without it), if there is a header row.
    pub fn header_cells(&self, cols: Option<&[usize]>) -> io::Result<Option<Cells>> {
        let mut out = None;
        if self.header && self.index.read().unwrap().rows > 0 {
            self.read_rows(&mut std::iter::once(0), cols, &mut |_, cells| {
                out = cells.cloned();
                true
            })?;
        }
        Ok(out)
    }

    /// `visit` by position in the file, the header being row 0.
    fn read_rows(
        &self,
        rows: &mut dyn Iterator<Item = usize>,
        cols: Option<&[usize]>,
        f: &mut dyn FnMut(usize, Option<&Cells>) -> bool,
    ) -> io::Result<()> {
        // Splitting stops after the last column wanted.
        let limit = cols.map_or(usize::MAX, |c| c.iter().max().map_or(0, |m| m.saturating_add(1)));
        let (mut buf, mut base) = (Vec::new(), 0);
        let (mut shadow, mut spans, mut cells) = (Vec::new(), Vec::<Span>::new(), Cells::default());
        let mut batch = Vec::with_capacity(1024);
        loop {
            batch.clear();
            {
                // Held only to copy positions, so indexing is not kept waiting.
                let ix = self.index.read().unwrap();
                while batch.len() < 1024 {
                    let Some(i) = rows.next() else { break };
                    if i >= ix.rows {
                        return Err(io::Error::new(io::ErrorKind::InvalidInput, "no such row"));
                    }
                    batch.push((i, ix.row(i)));
                }
            }
            if batch.is_empty() {
                return Ok(());
            }
            for &(i, (start, end, flags)) in &batch {
                if flags.has(RowFlags::TOO_LONG) {
                    if !f(i, None) {
                        return Ok(());
                    }
                    continue;
                }
                let held = base + buf.len() as u64;
                if start < base || end > held {
                    // Read ahead only when the rows come in order.
                    let near = start >= base && start <= held + WINDOW;
                    let ahead = if near { WINDOW.min(self.snap.len() - start) } else { 0 };
                    self.snap.read_into(start, end.max(start + ahead), &mut buf)?;
                    base = start;
                }
                let row = &buf[(start - base) as usize..(end - base) as usize];
                let (s, _) = self.format.shadow(row, true, &mut shadow);
                split(&self.format, s, self.limits.max_quoted, limit, &mut spans);
                cells.clear();
                match cols {
                    None => spans.iter().for_each(|&sp| value(&self.format, row, s, sp, &mut cells)),
                    Some(cols) => {
                        for &c in cols {
                            match spans.get(c) {
                                Some(&sp) => value(&self.format, row, s, sp, &mut cells),
                                None => cells.push(&[]),
                            }
                        }
                    }
                }
                if !f(i, Some(&cells)) {
                    return Ok(());
                }
            }
        }
    }
}

impl TableSource for Table {
    fn rows(&self) -> usize {
        self.index.read().unwrap().rows.saturating_sub(self.skipped())
    }
    fn columns(&self) -> usize {
        self.index.read().unwrap().widest
    }
    fn encoding(&self) -> Enc {
        self.snap.enc
    }
    fn visit(&self, rows: Rows, cols: Option<&[usize]>, f: &mut dyn FnMut(usize, Option<&Cells>) -> bool) -> io::Result<()> {
        let skip = self.skipped();
        let mut file_rows = (0..rows.len()).map(|i| rows.get(i).saturating_add(skip));
        self.read_rows(&mut file_rows, cols, &mut |i, c| f(i - skip, c))
    }
}
