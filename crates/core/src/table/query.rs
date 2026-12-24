//! Filtering and sorting. Both answer with row numbers; no cell is copied anywhere else.
use super::value::{value_of, Date, Decimal, Value};
use super::{decode, in_parts, Job, Rows, TableSource};
use crate::encoding::Enc;
use memchr::memmem::Finder;
use std::borrow::Cow;
use std::cmp::Ordering;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

/// What a cell must be. Texts are compared exactly, case included.
#[derive(Clone, Debug)]
pub enum Test {
    Equals(String),
    NotEquals(String),
    Contains(String),
    StartsWith(String),
    EndsWith(String),
    /// Nothing but white space.
    Blank,
    NotBlank,
    /// By value when the bound is a number or a date, and then only cells that are one
    /// too; otherwise as text.
    Greater(String),
    Less(String),
    /// Both ends included; a bound without a time covers its whole day.
    DateBetween(Option<String>, Option<String>),
    /// The syntax of the `regex` crate: no back-references or look-around.
    Regex(String),
}

/// Conditions joined by and (`All`) or or (`Any`). `All` of nothing is true.
#[derive(Clone, Debug)]
pub enum Filter {
    Cell(usize, Test),
    All(Vec<Filter>),
    Any(Vec<Filter>),
}

enum Bound {
    Number(Decimal),
    Date(Date),
    Text(String),
}

enum Check {
    Equals(String, bool),
    Contains(Finder<'static>),
    StartsWith(String),
    EndsWith(String),
    Blank(bool),
    Compare(Ordering, Bound),
    DateBetween(Date, Date),
    Regex(regex::Regex),
}

enum Node {
    Cell(usize, Check),
    All(Vec<Node>),
    Any(Vec<Node>),
}

fn invalid(what: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, what)
}

/// `cols` collects the columns read; a node refers to its place there.
fn compile(f: &Filter, cols: &mut Vec<usize>) -> io::Result<Node> {
    let (col, test) = match f {
        Filter::All(v) => return Ok(Node::All(v.iter().map(|f| compile(f, cols)).collect::<io::Result<_>>()?)),
        Filter::Any(v) => return Ok(Node::Any(v.iter().map(|f| compile(f, cols)).collect::<io::Result<_>>()?)),
        Filter::Cell(col, test) => (*col, test),
    };
    let slot = cols.iter().position(|&c| c == col).unwrap_or_else(|| {
        cols.push(col);
        cols.len() - 1
    });
    let bound = |s: &String| match (Decimal::parse(s), Date::parse(s)) {
        (Some(n), _) => Bound::Number(n),
        (None, Some(d)) => Bound::Date(d),
        _ => Bound::Text(s.clone()),
    };
    let date = |s: &Option<String>, open: Date| match s {
        None => Ok(open),
        Some(s) => Date::parse(s).ok_or_else(|| invalid(format!("not a date: {s}"))),
    };
    let check = match test {
        Test::Equals(s) => Check::Equals(s.clone(), true),
        Test::NotEquals(s) => Check::Equals(s.clone(), false),
        Test::Contains(s) => Check::Contains(Finder::new(s.as_bytes()).into_owned()),
        Test::StartsWith(s) => Check::StartsWith(s.clone()),
        Test::EndsWith(s) => Check::EndsWith(s.clone()),
        Test::Blank => Check::Blank(true),
        Test::NotBlank => Check::Blank(false),
        Test::Greater(s) => Check::Compare(Ordering::Greater, bound(s)),
        Test::Less(s) => Check::Compare(Ordering::Less, bound(s)),
        Test::DateBetween(from, to) => {
            let mut end = date(to, Date(u64::MAX))?;
            if to.as_ref().is_some_and(|s| !s.contains(':')) {
                end = end.end_of_day();
            }
            Check::DateBetween(date(from, Date(0))?, end)
        }
        Test::Regex(p) => Check::Regex(
            regex::RegexBuilder::new(p).size_limit(1 << 22).build().map_err(|e| invalid(e.to_string()))?,
        ),
    };
    Ok(Node::Cell(slot, check))
}

impl Node {
    fn matches(&self, cells: &[Cow<str>]) -> bool {
        match self {
            Node::All(v) => v.iter().all(|n| n.matches(cells)),
            Node::Any(v) => v.iter().any(|n| n.matches(cells)),
            Node::Cell(slot, check) => {
                let s: &str = &cells[*slot];
                match check {
                    Check::Equals(t, want) => (s == t) == *want,
                    Check::Contains(f) => f.find(s.as_bytes()).is_some(),
                    Check::StartsWith(t) => s.starts_with(t.as_str()),
                    Check::EndsWith(t) => s.ends_with(t.as_str()),
                    Check::Blank(want) => s.trim_ascii().is_empty() == *want,
                    Check::Compare(want, bound) => {
                        let found = match bound {
                            Bound::Number(n) => Decimal::parse(s).map(|v| v.cmp(n)),
                            Bound::Date(d) => Date::parse(s).map(|v| v.cmp(d)),
                            Bound::Text(t) => Some(s.cmp(t.as_str())),
                        };
                        found == Some(*want)
                    }
                    Check::DateBetween(from, to) => Date::parse(s).is_some_and(|d| *from <= d && d <= *to),
                    Check::Regex(r) => r.is_match(s),
                }
            }
        }
    }
}

#[derive(Default, Debug)]
pub struct Filtered {
    /// In the order they were given.
    pub rows: Vec<u32>,
    /// Rows too long to be looked at; they are not among `rows`.
    pub skipped: usize,
}

/// Row numbers are `u32`.
fn check_count(rows: &Rows) -> io::Result<()> {
    let fits = match rows {
        Rows::Range(r) => u32::try_from(r.end).is_ok(),
        Rows::List(l) => u32::try_from(l.len()).is_ok(),
    };
    fits.then_some(()).ok_or_else(|| invalid("too many rows".into()))
}

/// The rows that match. `None` if cancelled; `InvalidInput` for a bad pattern or date.
pub fn filter(source: &dyn TableSource, rows: Rows, filter: &Filter, job: &Job) -> io::Result<Option<Filtered>> {
    check_count(&rows)?;
    let mut cols = Vec::new();
    let node = compile(filter, &mut cols)?;
    let enc = source.encoding();
    let parts = in_parts(job, &rows, |_, part| {
        let mut out = Filtered::default();
        source.visit(part, Some(&cols), &mut |row, cells| {
            match cells {
                None => out.skipped += 1,
                Some(c) => {
                    // Few conditions name more columns than this; those that do pay for a list.
                    let mut few: [Cow<str>; 4] = Default::default();
                    let many: Vec<Cow<str>>;
                    let texts = if c.len() <= few.len() {
                        few.iter_mut().zip(c.iter()).for_each(|(t, v)| *t = decode(enc, v));
                        &few[..c.len()]
                    } else {
                        many = c.iter().map(|v| decode(enc, v)).collect();
                        &many[..]
                    };
                    if node.matches(texts) {
                        out.rows.push(row as u32);
                    }
                }
            }
            !job.cancelled()
        })?;
        Ok(out)
    })?;
    Ok(parts.map(|parts| {
        let mut all = Filtered { rows: Vec::with_capacity(parts.iter().map(|p| p.rows.len()).sum()), skipped: 0 };
        for p in parts {
            all.rows.extend(p.rows);
            all.skipped += p.skipped;
        }
        all
    }))
}

#[derive(Clone, Copy, Debug)]
pub struct SortKey {
    pub column: usize,
    pub descending: bool,
    /// Take every value as text, whatever it looks like.
    pub as_text: bool,
}

// The first byte of a key. Descending inverts a key, which keeps these below BLANK.
const NUMBER: u8 = 1;
const DATE: u8 = 2;
const TEXT: u8 = 3;
const BLANK: u8 = 0xFF;
/// The whole key of a row that is too long to read: after any blank.
const UNREAD: [u8; 2] = [BLANK, 0];

/// Appends bytes that order as the values do; no key is a prefix of another.
fn sort_key(enc: Enc, cell: &[u8], key: SortKey, out: &mut Vec<u8>) {
    let text = decode(enc, cell);
    let at = out.len();
    let value = match value_of(&text) {
        Value::Blank => return out.push(BLANK),
        _ if key.as_text => Value::Text,
        v => v,
    };
    match value {
        Value::Number(n) => {
            out.push(NUMBER);
            n.sort_key(out);
        }
        Value::Date(d) => {
            out.push(DATE);
            out.extend_from_slice(&d.0.to_be_bytes());
        }
        _ => {
            out.push(TEXT);
            // By code point. A NUL is written so that it still sorts after the end.
            for &b in text.as_bytes() {
                out.push(b);
                if b == 0 {
                    out.push(0xFF);
                }
            }
            out.extend_from_slice(&[0, 0]);
        }
    }
    if key.descending {
        out[at..].iter_mut().for_each(|b| *b = !*b);
    }
}

/// What a sort holds for each row besides its key.
const ROW_BYTES: usize = 48;

/// A stable sort of `rows`, returning them in their new order.
///
/// Ascending, a column has numbers first (by value), then dates (by time), then other
/// text (by code point); descending is the reverse. Blank cells are last either way, and
/// rows too long to read after them. Leading zeros and more than 15 digits are text.
///
/// Everything is held in memory: `OutOfMemory` if that would take more than `max_bytes`
/// (48 bytes a row, and the keys). Filter first, or sort by fewer columns.
/// `None` if cancelled.
pub fn sort(
    source: &dyn TableSource,
    rows: Rows,
    keys: &[SortKey],
    max_bytes: usize,
    job: &Job,
) -> io::Result<Option<Vec<u32>>> {
    check_count(&rows)?;
    let too_big = || io::Error::new(io::ErrorKind::OutOfMemory, "sorting these rows needs more memory than allowed");
    let max_bytes = max_bytes.min(u32::MAX as usize);
    let fixed = rows.len().checked_mul(ROW_BYTES).filter(|&n| n <= max_bytes).ok_or_else(too_big)?;
    let used = AtomicUsize::new(fixed);
    let cols: Vec<usize> = keys.iter().map(|k| k.column).collect();
    let enc = source.encoding();
    // Per part: the keys end to end, where each ends, and the rows.
    let parts = in_parts(job, &rows, |_, part| {
        let (mut bytes, mut ends, mut ids) = (Vec::new(), Vec::with_capacity(part.len()), Vec::with_capacity(part.len()));
        let mut full = false;
        source.visit(part, Some(&cols), &mut |row, cells| {
            let at = bytes.len();
            match cells {
                Some(c) => c.iter().zip(keys).for_each(|(v, &k)| sort_key(enc, v, k, &mut bytes)),
                None => bytes.extend_from_slice(&UNREAD),
            }
            full = used.fetch_add(bytes.len() - at, Relaxed) + (bytes.len() - at) > max_bytes;
            ends.push(bytes.len() as u32);
            ids.push(row as u32);
            !full && !job.cancelled()
        })?;
        if full {
            return Err(too_big());
        }
        bytes.shrink_to_fit();
        Ok((bytes, ends, ids))
    })?;
    let Some(parts) = parts else { return Ok(None) };
    let key = |pos: u32| {
        let (part, i) = (pos as usize / super::PART, pos as usize % super::PART);
        let (bytes, ends, _) = &parts[part];
        &bytes[if i == 0 { 0 } else { ends[i - 1] as usize }..ends[i] as usize]
    };
    // The first bytes of each key, beside its position, settle most comparisons.
    let mut order: Vec<([u64; 2], u32)> = (0..rows.len() as u32)
        .map(|pos| {
            let mut head = [0; 16];
            let k = key(pos);
            let n = k.len().min(16);
            head[..n].copy_from_slice(&k[..n]);
            let head = u128::from_be_bytes(head);
            ([(head >> 64) as u64, head as u64], pos)
        })
        .collect();
    let compare = |a: &([u64; 2], u32), b: &([u64; 2], u32)| {
        a.0.cmp(&b.0).then_with(|| key(a.1).cmp(key(b.1))).then(a.1.cmp(&b.1))
    };
    // Runs are sorted side by side; the final sort finds them and merges.
    let run = order.len().div_ceil(job.threads.max(1)).max(super::PART);
    std::thread::scope(|s| {
        for chunk in order.chunks_mut(run) {
            let work = || {
                if !job.cancelled() {
                    chunk.sort_unstable_by(compare);
                }
            };
            // Without a thread, the final sort does this run too.
            let _ = std::thread::Builder::new().spawn_scoped(s, work);
        }
    });
    if job.cancelled() {
        return Ok(None);
    }
    order.sort_by(compare);
    Ok((!job.cancelled()).then(|| {
        order.iter().map(|&(_, pos)| parts[pos as usize / super::PART].2[pos as usize % super::PART]).collect()
    }))
}
