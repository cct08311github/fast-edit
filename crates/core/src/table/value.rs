//! Numbers and dates as written, without floating point.
use std::cmp::Ordering;

/// Significant digits a number may have to be calculated with.
const DIGITS: usize = 38;
/// Longer digit strings are identifiers: accounts and cards, not amounts.
pub const TEXT_DIGITS: usize = 15;

/// An exact decimal number: `mantissa / 10^scale`.
#[derive(Clone, Copy, Debug)]
pub struct Decimal {
    mantissa: i128,
    scale: u32,
    /// Significant digits as written.
    digits: u32,
}

impl Decimal {
    pub const ZERO: Decimal = Decimal { mantissa: 0, scale: 0, digits: 0 };

    /// Accepts a sign or parentheses for negative, groups of thousands and a fraction.
    /// A leading zero (`007`), an exponent or more than 38 digits make it text.
    pub fn parse(s: &str) -> Option<Decimal> {
        let s = s.trim_ascii();
        let (negative, s) = match s.as_bytes() {
            [b'(', .., b')'] => (true, &s[1..s.len() - 1]),
            [b'-', ..] => (true, &s[1..]),
            [b'+', ..] => (false, &s[1..]),
            _ => (false, s),
        };
        let (int, frac) = match s.split_once('.') {
            Some((_, "")) => return None,
            Some(p) => p,
            None => (s, ""),
        };
        let mut groups = int.split(',');
        let first = groups.next()?;
        let grouped = first.len() != int.len();
        if grouped && (first.is_empty() || first.len() > 3 || groups.any(|g| g.len() != 3)) {
            return None;
        }
        if int.len() > 1 && int.starts_with('0') || int.is_empty() && frac.is_empty() {
            return None;
        }
        let (mut mantissa, mut digits) = (0i128, 0);
        for c in int.bytes().filter(|&c| c != b',').chain(frac.bytes()) {
            if !c.is_ascii_digit() {
                return None;
            }
            digits += (digits > 0 || c != b'0') as usize;
            if digits > DIGITS {
                return None;
            }
            mantissa = mantissa * 10 + (c - b'0') as i128;
        }
        if frac.len() > DIGITS {
            return None;
        }
        let mantissa = if negative { -mantissa } else { mantissa };
        Some(Decimal { mantissa, scale: frac.len() as u32, digits: digits as u32 })
    }

    /// Too long to be taken for a number unless asked.
    pub fn is_long(&self) -> bool {
        self.digits as usize > TEXT_DIGITS
    }

    /// Whole part and fraction, the fraction scaled to 38 places. Both carry the sign.
    fn parts(&self) -> (i128, i128) {
        let one = 10i128.pow(self.scale);
        (self.mantissa / one, self.mantissa % one * 10i128.pow(DIGITS as u32 - self.scale))
    }

    /// `None` when the exact result does not fit.
    pub fn checked_add(self, o: Decimal) -> Option<Decimal> {
        let scale = self.scale.max(o.scale);
        Some(Decimal { mantissa: self.aligned(scale)?.checked_add(o.aligned(scale)?)?, scale, digits: 0 })
    }

    /// The mantissa at a scale no smaller than its own.
    fn aligned(&self, scale: u32) -> Option<i128> {
        match scale - self.scale {
            0 => Some(self.mantissa),
            more => self.mantissa.checked_mul(10i128.checked_pow(more)?),
        }
    }

    /// Appends bytes that compare as the numbers do, none a prefix of another. Only for
    /// numbers that are not `is_long`.
    pub(super) fn sort_key(&self, out: &mut Vec<u8>) {
        out.push((self.mantissa.signum() + 2) as u8);
        let at = out.len();
        // Fifteen digits fit in 64 bits, and the whole part of them in seven bytes.
        let magnitude = self.mantissa.unsigned_abs() as u64;
        let (int, mut frac) = match 10u64.checked_pow(self.scale) {
            Some(one) => (magnitude / one, magnitude % one),
            None => (0, magnitude),
        };
        out.extend_from_slice(&int.to_be_bytes()[1..]);
        // The digits of the fraction, without trailing zeros.
        let mut places = self.scale as usize;
        while places > 0 && frac % 10 == 0 {
            (frac, places) = (frac / 10, places - 1);
        }
        let from = out.len();
        out.resize(from + places, b'0');
        for d in out[from..].iter_mut().rev() {
            *d = b'0' + (frac % 10) as u8;
            frac /= 10;
        }
        out.push(0);
        // A larger magnitude is a smaller negative number.
        if self.mantissa < 0 {
            out[at..].iter_mut().for_each(|b| *b = !*b);
        }
    }
}

impl PartialEq for Decimal {
    fn eq(&self, o: &Decimal) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Decimal {}
impl PartialOrd for Decimal {
    fn partial_cmp(&self, o: &Decimal) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Decimal {
    fn cmp(&self, o: &Decimal) -> Ordering {
        // Dividing 128-bit numbers is slow; multiplying up to one scale usually will do.
        let scale = self.scale.max(o.scale);
        match (self.aligned(scale), o.aligned(scale)) {
            (Some(a), Some(b)) => a.cmp(&b),
            _ => self.parts().cmp(&o.parts()),
        }
    }
}
impl std::fmt::Display for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let sign = if self.mantissa < 0 { "-" } else { "" };
        let scale = self.scale as usize;
        let digits = format!("{:0>w$}", self.mantissa.unsigned_abs(), w = scale + 1);
        let (int, frac) = digits.split_at(digits.len() - scale);
        let point = if scale > 0 { "." } else { "" };
        write!(f, "{sign}{int}{point}{frac}")
    }
}

/// A date with an optional time, comparable as a number.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Date(pub(super) u64);

const DAY: u64 = 86_400 * 1_000_000;

impl Date {
    /// `2024-01-31`, `2024/1/31`, `20240131`, or `113/01/31` in the Minguo calendar; all
    /// but the compact form may be followed by ` 13:05`, `T13:05:09` or `13:05:09.5`.
    pub fn parse(s: &str) -> Option<Date> {
        let s = s.trim_ascii();
        let (date, time) = match s.find([' ', 'T']) {
            Some(i) => (&s[..i], Some(&s[i + 1..])),
            None => (s, None),
        };
        let number = |s: &str, len: std::ops::RangeInclusive<usize>| {
            (len.contains(&s.len()) && s.bytes().all(|c| c.is_ascii_digit())).then(|| s.parse::<u64>().ok()).flatten()
        };
        let (y, m, d) = if date.len() == 8 && time.is_none() && date.bytes().all(|c| c.is_ascii_digit()) {
            let n = number(date, 8..=8)?;
            let y = n / 10_000;
            if !(1900..2200).contains(&y) {
                return None;
            }
            (y, n / 100 % 100, n % 100)
        } else {
            let sep = if date.contains('/') { '/' } else { '-' };
            let mut p = date.split(sep);
            let (y, m, d) = (p.next()?, p.next()?, p.next()?);
            if p.next().is_some() {
                return None;
            }
            let year = match number(y, 3..=4)? {
                v if y.len() == 4 => v,
                v @ 100..=199 if sep == '/' => v + 1911,
                _ => return None,
            };
            (year, number(m, 1..=2)?, number(d, 1..=2)?)
        };
        let leap = y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
        let days = match m {
            2 => 28 + leap as u64,
            4 | 6 | 9 | 11 => 30,
            1..=12 => 31,
            _ => return None,
        };
        if d == 0 || d > days {
            return None;
        }
        let micros = match time {
            None => 0,
            Some(t) => {
                let (t, frac) = t.split_once('.').map_or((t, None), |(a, b)| (a, Some(b)));
                let mut p = t.split(':');
                let h = number(p.next()?, 1..=2)?;
                let min = number(p.next()?, 2..=2)?;
                let sec = p.next().map(|s| number(s, 2..=2));
                if p.next().is_some() || h > 23 || min > 59 || frac.is_some() && sec.is_none() {
                    return None;
                }
                let sec = sec.unwrap_or(Some(0)).filter(|&s| s < 60)?;
                let frac = match frac {
                    Some(f) => number(f, 1..=9)? * 1_000_000 / 10u64.pow(f.len() as u32),
                    None => 0,
                };
                (h * 3600 + min * 60 + sec) * 1_000_000 + frac
            }
        };
        Some(Date(((y * 13 + m) * 32 + d) * DAY + micros))
    }

    /// The last moment of the same day.
    pub(super) fn end_of_day(self) -> Date {
        Date(self.0 / DAY * DAY + DAY - 1)
    }
}

/// What a value looks like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Blank,
    Integer,
    Decimal,
    Date,
    Text,
}

/// A value as sorting and type detection take it: a number only if it can be one without
/// losing anything, so leading zeros and more than 15 digits are text.
#[derive(Clone, Copy)]
pub(super) enum Value {
    Blank,
    Number(Decimal),
    Date(Date),
    Text,
}

pub(super) fn value_of(s: &str) -> Value {
    if s.trim_ascii().is_empty() {
        Value::Blank
    } else if let Some(n) = Decimal::parse(s) {
        if n.is_long() { Value::Text } else { Value::Number(n) }
    } else if let Some(d) = Date::parse(s) {
        Value::Date(d)
    } else {
        Value::Text
    }
}

pub fn kind_of(s: &str) -> Kind {
    let compact = {
        let t = s.trim_ascii();
        t.len() == 8 && t.bytes().all(|c| c.is_ascii_digit()) && Date::parse(t).is_some()
    };
    match value_of(s) {
        _ if compact => Kind::Date,
        Value::Blank => Kind::Blank,
        Value::Number(n) if n.scale > 0 => Kind::Decimal,
        Value::Number(_) => Kind::Integer,
        Value::Date(_) => Kind::Date,
        Value::Text => Kind::Text,
    }
}
