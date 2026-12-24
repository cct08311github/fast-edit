//! What is in a column, and which rows share a key.
use super::value::{value_of, Date, Decimal, Value};
use super::{decode, in_parts, Cells, Job, Rows, TableSource};
use std::collections::hash_map::RandomState;
use std::collections::HashMap;
use std::hash::BuildHasher;
use std::io;
use std::sync::Mutex;

/// Memory for telling values apart, per call, shared by the columns.
const DISTINCT_BYTES: usize = 256 * 1024 * 1024;
/// What one entry costs besides its value.
const ENTRY_BYTES: usize = 48;
const TOP: usize = 10;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ColumnStats {
    pub rows: u64,
    /// Nothing but white space, or no such field.
    pub blank: u64,
    /// Different values among those not blank.
    pub distinct: u64,
    /// False: there were too many to keep. `distinct` is then "at least", and so is each
    /// count in `top`, which may also miss values.
    pub exact: bool,
    /// The most common values and how often each occurs.
    pub top: Vec<(String, u64)>,
    /// Values that were added up. Unlike sorting, this takes long numbers, and counts
    /// them in `long_numbers` as well.
    pub numbers: u64,
    pub long_numbers: u64,
    /// Not blank and not a number: left out of `sum`.
    pub non_numeric: u64,
    /// `None` without numbers, or when it does not fit (`overflow`).
    pub sum: Option<String>,
    pub overflow: bool,
    /// Smallest and largest, as written: of the numbers, of the dates, and of the rest.
    pub number_range: Option<(String, String)>,
    pub date_range: Option<(String, String)>,
    pub text_range: Option<(String, String)>,
    /// Rows too long to be looked at; they are counted nowhere else.
    pub skipped: u64,
}

type Range<K> = Option<((K, String), (K, String))>;

fn widen<K: Ord + Clone>(range: &mut Range<K>, key: &K, text: &str) {
    match range {
        None => *range = Some(((key.clone(), text.into()), (key.clone(), text.into()))),
        Some((lo, hi)) => {
            if *key < lo.0 {
                *lo = (key.clone(), text.into());
            }
            if *key > hi.0 {
                *hi = (key.clone(), text.into());
            }
        }
    }
}
fn merge<K: Ord + Clone>(into: &mut Range<K>, from: Range<K>) {
    if let Some((lo, hi)) = from {
        widen(into, &lo.0, &lo.1);
        widen(into, &hi.0, &hi.1);
    }
}
fn texts<K>(range: Range<K>) -> Option<(String, String)> {
    range.map(|(lo, hi)| (lo.1, hi.1))
}

/// One thread's share of a column.
#[derive(Default)]
struct Part {
    s: ColumnStats,
    sum: Option<Decimal>,
    numbers: Range<Decimal>,
    dates: Range<Date>,
    other: Range<String>,
}

/// The distinct values of a column and their counts, shared by the threads so that a
/// value once kept has its exact count.
#[derive(Default)]
struct Values {
    counts: HashMap<Box<[u8]>, u64>,
    held: usize,
    dropped: bool,
}
impl Values {
    fn count(&mut self, value: &[u8], max: usize, max_bytes: usize) {
        if let Some(c) = self.counts.get_mut(value) {
            *c += 1;
        } else if self.counts.len() < max && self.held + value.len() + ENTRY_BYTES <= max_bytes {
            self.held += value.len() + ENTRY_BYTES;
            self.counts.insert(value.into(), 1);
        } else {
            self.dropped = true;
        }
    }
}

impl Part {
    fn add_to_sum(&mut self, n: Decimal) {
        match self.sum.unwrap_or(Decimal::ZERO).checked_add(n) {
            Some(sum) => self.sum = Some(sum),
            None => self.s.overflow = true,
        }
    }
    /// Returns whether the value is one to count, not being blank.
    fn add(&mut self, text: &str) -> bool {
        self.s.rows += 1;
        if text.trim_ascii().is_empty() {
            self.s.blank += 1;
            return false;
        }
        if let Some(n) = Decimal::parse(text) {
            self.s.numbers += 1;
            self.s.long_numbers += n.is_long() as u64;
            self.add_to_sum(n);
            widen(&mut self.numbers, &n, text);
            return true;
        }
        self.s.non_numeric += 1;
        match value_of(text) {
            Value::Date(d) => widen(&mut self.dates, &d, text),
            _ => match &self.other {
                // Without making a copy of every value.
                Some((lo, hi)) if text >= lo.0.as_str() && text <= hi.0.as_str() => {}
                _ => widen(&mut self.other, &text.to_string(), text),
            },
        }
        true
    }
    fn merge(&mut self, o: Part) {
        let (a, b) = (&mut self.s, &o.s);
        a.rows += b.rows;
        a.blank += b.blank;
        a.numbers += b.numbers;
        a.long_numbers += b.long_numbers;
        a.non_numeric += b.non_numeric;
        a.overflow |= b.overflow;
        a.skipped += b.skipped;
        if let Some(n) = o.sum {
            self.add_to_sum(n);
        }
        merge(&mut self.numbers, o.numbers);
        merge(&mut self.dates, o.dates);
        merge(&mut self.other, o.other);
    }
    fn finish(self, values: Values, source: &dyn TableSource) -> ColumnStats {
        let mut s = self.s;
        s.distinct = values.counts.len() as u64;
        s.exact = !values.dropped;
        let mut top: Vec<(Box<[u8]>, u64)> = values.counts.into_iter().collect();
        let order = |a: &(Box<[u8]>, u64), b: &(Box<[u8]>, u64)| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0));
        if top.len() > TOP {
            top.select_nth_unstable_by(TOP - 1, order);
            top.truncate(TOP);
        }
        top.sort_unstable_by(order);
        s.top = top.into_iter().map(|(v, n)| (decode(source.encoding(), &v).into_owned(), n)).collect();
        s.sum = self.sum.filter(|_| !s.overflow).map(|n| n.to_string());
        s.number_range = texts(self.numbers);
        s.date_range = texts(self.dates);
        s.text_range = texts(self.other);
        s
    }
}

/// One entry for each of `cols`. No more than `max_distinct` values of a column are told
/// apart; when there are more, which of them were kept may differ from run to run.
/// `None` if cancelled.
pub fn column_stats(
    source: &dyn TableSource,
    rows: Rows,
    cols: &[usize],
    max_distinct: usize,
    job: &Job,
) -> io::Result<Option<Vec<ColumnStats>>> {
    let max_bytes = DISTINCT_BYTES / cols.len().max(1);
    let enc = source.encoding();
    let new = || cols.iter().map(|_| Part::default()).collect::<Vec<_>>();
    let values: Vec<Mutex<Values>> = cols.iter().map(|_| Mutex::default()).collect();
    // As many accumulators as threads, not one for every part of the rows.
    let pool: Mutex<Vec<Vec<Part>>> = Mutex::new(Vec::new());
    let done = in_parts(job, &rows, |_, part| {
        let mut acc = pool.lock().unwrap().pop().unwrap_or_else(new);
        // The values of each column to be counted, gathered so each lock is taken once.
        let mut held: Vec<Cells> = cols.iter().map(|_| Cells::default()).collect();
        source.visit(part, Some(cols), &mut |_, cells| {
            match cells {
                None => acc.iter_mut().for_each(|a| a.s.skipped += 1),
                Some(c) => {
                    for ((a, held), v) in acc.iter_mut().zip(&mut held).zip(c.iter()) {
                        if a.add(&decode(enc, v)) {
                            held.push(v);
                        }
                    }
                }
            }
            !job.cancelled()
        })?;
        pool.lock().unwrap().push(acc);
        // Whichever column is free first.
        let mut left: Vec<usize> = (0..cols.len()).filter(|&i| !held[i].is_empty()).collect();
        while let Some(&first) = left.first() {
            let free = left.iter().find_map(|&i| values[i].try_lock().ok().map(|v| (i, v)));
            let (i, mut v) = free.unwrap_or_else(|| (first, values[first].lock().unwrap()));
            held[i].iter().for_each(|value| v.count(value, max_distinct, max_bytes));
            left.retain(|&c| c != i);
        }
        Ok(())
    })?;
    if done.is_none() {
        return Ok(None);
    }
    let mut all = new();
    for acc in pool.into_inner().unwrap() {
        all.iter_mut().zip(acc).for_each(|(a, b)| a.merge(b));
    }
    let values = values.into_iter().map(|v| v.into_inner().unwrap());
    Ok(Some(all.into_iter().zip(values).map(|(p, v)| p.finish(v, source)).collect()))
}

/// The raw values of a key, told apart however they are cut into cells.
fn key_bytes(cells: &Cells, out: &mut Vec<u8>) {
    out.clear();
    for v in cells.iter() {
        out.extend_from_slice(&(v.len() as u64).to_le_bytes());
        out.extend_from_slice(v);
    }
}

#[derive(Default, Debug)]
pub struct Duplicates {
    /// Rows that share a key, two or more, in the order given; groups by first row.
    pub groups: Vec<Vec<u32>>,
    /// Rows too long to be compared.
    pub skipped: usize,
}

/// Rows whose values in `cols` are written exactly alike. `OutOfMemory` if telling them
/// apart would take more than `max_bytes`; `None` if cancelled.
pub fn duplicates(
    source: &dyn TableSource,
    rows: Rows,
    cols: &[usize],
    max_bytes: usize,
    job: &Job,
) -> io::Result<Option<Duplicates>> {
    let state = RandomState::new();
    duplicates_by(source, rows, cols, max_bytes, job, &|key| state.hash_one(key))
}

fn duplicates_by(
    source: &dyn TableSource,
    rows: Rows,
    cols: &[usize],
    max_bytes: usize,
    job: &Job,
    hash: &(dyn Fn(&[u8]) -> u64 + Sync),
) -> io::Result<Option<Duplicates>> {
    let too_big = || io::Error::new(io::ErrorKind::OutOfMemory, "finding duplicates needs more memory than allowed");
    // A hash and a position for every row, and the same again while they are put together.
    let fixed = rows.len().checked_mul(32).filter(|&n| n <= max_bytes && u32::try_from(n / 32).is_ok()).ok_or_else(too_big)?;
    let parts = in_parts(job, &rows, |first, part| {
        let (mut out, mut key, mut pos, mut skipped) = (Vec::with_capacity(part.len()), Vec::new(), first as u32, 0);
        source.visit(part, Some(cols), &mut |_, cells| {
            match cells {
                Some(c) => {
                    key_bytes(c, &mut key);
                    out.push((hash(&key), pos));
                }
                None => skipped += 1,
            }
            pos += 1;
            !job.cancelled()
        })?;
        Ok((out, skipped))
    })?;
    let Some(parts) = parts else { return Ok(None) };
    let mut found = Duplicates::default();
    let mut hashes = Vec::with_capacity(rows.len());
    for (part, skipped) in parts {
        hashes.extend(part);
        found.skipped += skipped;
    }
    hashes.sort_unstable();
    // Only rows whose hash is shared can be duplicates. Their values are read again and
    // compared, in the order of the rows.
    let mut suspects: Vec<u32> = Vec::new();
    for run in hashes.chunk_by(|a, b| a.0 == b.0).filter(|r| r.len() > 1) {
        suspects.extend(run.iter().map(|h| h.1));
    }
    drop(hashes);
    suspects.sort_unstable();
    let ids: Vec<u32> = suspects.iter().map(|&p| rows.get(p as usize) as u32).collect();
    let mut used = fixed;
    let mut groups: Vec<Vec<u32>> = Vec::new();
    let mut known: HashMap<Vec<u8>, usize> = HashMap::new();
    let (mut key, mut full) = (Vec::new(), false);
    source.visit(Rows::List(&ids), Some(cols), &mut |row, cells| {
        let Some(c) = cells else { return true };
        key_bytes(c, &mut key);
        match known.get(&key) {
            Some(&g) => groups[g].push(row as u32),
            None => {
                used += key.len() + ENTRY_BYTES;
                full = used > max_bytes;
                known.insert(key.clone(), groups.len());
                groups.push(vec![row as u32]);
            }
        }
        !full && !job.cancelled()
    })?;
    if full {
        return Err(too_big());
    }
    if job.cancelled() {
        return Ok(None);
    }
    // A shared hash with different values leaves groups of one.
    groups.retain(|g| g.len() > 1);
    found.groups = groups;
    Ok(Some(found))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{Limits, Table};
    use crate::{Enc, Snapshot, Source};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn values_with_one_hash_are_still_told_apart() {
        let snap = Snapshot::from_source(Source::from_bytes(b"a,1\nb,2\na,1\nc,3\nb,9\na,1\n".to_vec(), Enc::Utf8), Enc::Utf8);
        let t = Table::new(snap, ',', false, Limits::default()).unwrap();
        let no = AtomicBool::new(false);
        t.build(&no, &|_| {}).unwrap();
        let job = Job { threads: 2, cancel: &no, progress: &|_| {} };
        let d = duplicates_by(&t, Rows::Range(0..6), &[0, 1], 1 << 20, &job, &|_| 7).unwrap().unwrap();
        assert_eq!(d.groups, [vec![0, 2, 5]]);
    }
}
