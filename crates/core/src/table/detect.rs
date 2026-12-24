//! Guesses the delimiter, the header row and the column types from the first rows. The
//! caller can use any other answer: `Table::new` takes the delimiter and the header, and
//! sorting can be told to take a column as text.
use super::value::{kind_of, Decimal, Kind};
use super::{decode, Limits, Rows, Table, TableSource};
use crate::tree::Snapshot;
use std::collections::HashSet;
use std::io;
use std::sync::atomic::AtomicBool;

const SAMPLE_BYTES: u64 = 1024 * 1024;
const HEADER_ROWS: usize = 200;
const TYPE_ROWS: usize = 1000;
const TYPE_COLUMNS: usize = 1000;

/// Each confidence is between 0 (a mere default) and 1.
#[derive(Clone, Copy, Debug)]
pub struct Guess {
    pub delimiter: char,
    pub delimiter_confidence: f32,
    pub header: bool,
    pub header_confidence: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColumnType {
    pub kind: Kind,
    /// The share of the sampled values that fit.
    pub confidence: f32,
}

/// Reads at most the first megabyte.
pub fn detect(snap: &Snapshot) -> io::Result<Guess> {
    let mut best: Option<(f32, usize, char, Vec<Vec<String>>)> = None;
    for delimiter in [',', '\t', ';', '|'] {
        let limits = Limits { max_rows: HEADER_ROWS, ..Limits::default() };
        let t = Table::new(snap.clone(), delimiter, false, limits)?;
        t.scan(SAMPLE_BYTES, &AtomicBool::new(false), &|_| {})?;
        let mut rows = Vec::new();
        t.visit(Rows::Range(0..t.rows()), None, &mut |_, cells| {
            if let Some(c) = cells {
                rows.push(c.iter().take(TYPE_COLUMNS).map(|v| decode(snap.enc, v).into_owned()).collect::<Vec<_>>());
            }
            true
        })?;
        // The most common number of fields, and the share of rows that have it.
        let mut counts: Vec<usize> = rows.iter().map(Vec::len).collect();
        counts.sort_unstable();
        let mode = counts.chunk_by(|a, b| a == b).max_by_key(|c| c.len());
        let (fields, share) = mode.map_or((0, 0.0), |m| (m[0], m.len() as f32 / rows.len() as f32));
        let share = if fields > 1 { share } else { 0.0 };
        if best.as_ref().is_none_or(|b| (share, fields) > (b.0, b.1) && share > 0.0) {
            best = Some((share, fields, delimiter, rows));
        }
    }
    let (share, _, delimiter, rows) = best.unwrap_or((0.0, 0, ',', Vec::new()));
    // One or two rows that agree prove little.
    let delimiter_confidence = share * (rows.len() as f32 / 5.0).min(1.0);
    let (header, header_confidence) = header(&rows);
    Ok(Guess { delimiter, delimiter_confidence, header, header_confidence })
}

fn header(rows: &[Vec<String>]) -> (bool, f32) {
    let Some((first, body)) = rows.split_first().filter(|(_, b)| !b.is_empty()) else { return (false, 0.3) };
    let has_digit = |s: &str| s.bytes().any(|c| c.is_ascii_digit());
    // Numbers and dates do not name columns.
    if first.iter().any(|s| !matches!(kind_of(s), Kind::Blank | Kind::Text) || Decimal::parse(s).is_some()) {
        return (false, 0.9);
    }
    let column = |c: usize| body.iter().filter_map(move |r| r.get(c)).filter(|v| !v.trim().is_empty());
    let digits_below = first.iter().enumerate().any(|(c, name)| {
        !has_digit(name) && column(c).next().is_some() && column(c).all(|v| has_digit(v))
    });
    let mut seen = HashSet::new();
    let repeated = first.iter().enumerate().any(|(c, name)| !seen.insert(name) || column(c).any(|v| v == name));
    let blank = first.iter().any(|s| s.trim().is_empty());
    let (header, confidence): (bool, f32) = match (digits_below, repeated) {
        (true, _) => (true, 0.9),
        (false, true) => (false, 0.6),
        (false, false) => (true, 0.5),
    };
    (header, if blank { confidence - 0.2 } else { confidence })
}

/// The types of the first columns, from the first thousand rows. A column with any
/// leading zero or very long number is text, so that nothing rewrites it.
pub fn column_types(source: &dyn TableSource) -> io::Result<Vec<ColumnType>> {
    let cols: Vec<usize> = (0..source.columns().min(TYPE_COLUMNS)).collect();
    // Per column: integers, decimals, dates, texts, and whether digits must stay text.
    let mut seen = vec![([0usize; 4], false); cols.len()];
    source.visit(Rows::Range(0..source.rows().min(TYPE_ROWS)), Some(&cols), &mut |_, cells| {
        for (s, v) in seen.iter_mut().zip(cells.iter().flat_map(|c| c.iter())) {
            let v = decode(source.encoding(), v);
            match kind_of(&v) {
                Kind::Blank => continue,
                Kind::Integer => s.0[0] += 1,
                Kind::Decimal => s.0[1] += 1,
                Kind::Date => s.0[2] += 1,
                Kind::Text => {
                    s.0[3] += 1;
                    let t = v.trim();
                    s.1 |= t.len() > 1 && t.bytes().all(|c| c.is_ascii_digit());
                }
            }
        }
        true
    })?;
    Ok(seen
        .into_iter()
        .map(|([int, dec, date, text], identifiers)| {
            let all = int + dec + date + text;
            let (kind, fit) = if all == 0 {
                (Kind::Blank, 0)
            } else if identifiers {
                (Kind::Text, all)
            } else if (int + dec) * 10 >= all * 9 {
                (if dec == 0 { Kind::Integer } else { Kind::Decimal }, int + dec)
            } else if date * 10 >= all * 9 {
                (Kind::Date, date)
            } else {
                // Anything can be read as text.
                (Kind::Text, all)
            };
            ColumnType { kind, confidence: if all == 0 { 1.0 } else { fit as f32 / all as f32 } }
        })
        .collect())
}
