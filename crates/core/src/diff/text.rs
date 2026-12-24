//! Reading a snapshot as lines of comparable text, in blocks.
use super::{Options, Span};
use crate::encoding::Enc;
use crate::tree::Snapshot;
use std::collections::hash_map::{DefaultHasher, RandomState};
use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};

const STEP: u64 = 256 * 1024;
/// A line longer than this is taken in segments.
const SEGMENT: usize = 64 * 1024;
/// Equal lines left around the part that is searched, so a change can still be
/// moved to a better boundary.
const MARGIN: u64 = 64;

pub(super) const BLANK: u8 = 1;
/// Starts with a closing bracket or `end`.
pub(super) const CLOSER: u8 = 2;

/// One line, or a group of lines when there are too many.
#[derive(Clone, Copy)]
pub(super) struct Unit {
    pub start: u64,
    pub line: u64,
    /// Equal for equal content.
    pub sym: u32,
    /// 0 none, 1 LF, 2 CRLF.
    pub eol: u8,
    pub indent: u8,
    /// Text other than white space, up to 255.
    pub weight: u8,
    flags: u8,
}
impl Unit {
    pub fn has(&self, flag: u8) -> bool {
        self.flags & flag != 0
    }
    pub fn key(&self, ignore_eol: bool) -> u32 {
        self.sym * 4 + if ignore_eol { 0 } else { self.eol as u32 }
    }
}

pub(super) struct Doc {
    pub units: Vec<Unit>,
    /// Byte offset and line number after the last unit.
    pub end: (u64, u64),
}
impl Doc {
    /// Byte offset and line number where unit `i` starts.
    pub fn at(&self, i: usize) -> (u64, u64) {
        self.units.get(i).map_or(self.end, |u| (u.start, u.line))
    }
    pub fn span(&self, r: (usize, usize)) -> Span {
        let (a, b) = (self.at(r.0), self.at(r.1));
        Span { bytes: a.0..b.0, lines: a.1..b.1 }
    }
}

pub(super) enum Stop {
    Cancelled,
    TooMany,
    Io(io::Error),
}

/// Calls `f` with each character of `b` and its bytes; bytes that are no
/// character come as `Err`. `b` must start and end on character boundaries.
pub(super) fn chars<'a>(enc: Enc, b: &'a [u8], mut f: impl FnMut(Result<char, &'a [u8]>, Range<usize>)) {
    if enc == Enc::Utf8 {
        let mut at = 0;
        for chunk in b.utf8_chunks() {
            for c in chunk.valid().chars() {
                f(Ok(c), at..at + c.len_utf8());
                at += c.len_utf8();
            }
            let bad = chunk.invalid();
            if !bad.is_empty() {
                f(Err(bad), at..at + bad.len());
                at += bad.len();
            }
        }
        return;
    }
    let d = enc.decode(b);
    let replacement = enc.encode("\u{FFFD}").ok();
    let mut i = 0;
    while i < d.text.len() {
        let from = d.offsets[i];
        let n = d.offsets[i..d.text.len()].iter().take_while(|&&o| o == from).count();
        let units = &d.text[i..i + n];
        i += n;
        let range = from as usize..d.offsets[i] as usize;
        let raw = &b[range.clone()];
        // A surrogate pair comes as one character of four bytes.
        if units == [0xFFFD] && replacement.as_deref() != Some(raw) {
            f(Err(raw), range);
        } else {
            char::decode_utf16(units.iter().copied()).for_each(|c| f(c.map_err(|_| raw), range.clone()));
        }
    }
}

/// Appends the form of a character that is compared: UTF-8, with a byte UTF-8
/// never uses before each undecodable byte, tagged with its encoding.
pub(super) fn normalize(c: Result<char, &[u8]>, enc: Enc, opts: &Options, out: &mut Vec<u8>) {
    let mut utf8 = |c: char| out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    match c {
        Ok(c) if opts.ignore_space && c.is_whitespace() => {}
        Ok(c) if opts.ignore_case => c.to_lowercase().for_each(utf8),
        Ok(c) => utf8(c),
        Err(bad) => bad.iter().for_each(|&b| out.extend_from_slice(&[0xFF, enc as u8, b])),
    }
}

/// Indentation and whether the line closes a block, from its first bytes.
fn shape(seg: &[u8]) -> (u8, bool) {
    // Dropping zero bytes makes UTF-16 read like ASCII here.
    let mut b = seg.iter().copied().filter(|&c| c != 0).peekable();
    let mut indent = 0u8;
    while let Some(c) = b.next_if(|&c| c == b' ' || c == b'\t') {
        indent = indent.saturating_add(if c == b'\t' { 4 } else { 1 });
    }
    let w: Vec<u8> = b.take(4).map(|c| c.to_ascii_lowercase()).collect();
    let end = w.starts_with(b"end") && !w.get(3).is_some_and(|c| c.is_ascii_alphanumeric() || *c == b'_');
    (indent, end || matches!(w.first(), Some(b'}' | b')' | b']')))
}

/// A line being read.
struct Line {
    start: u64,
    hash: DefaultHasher,
    len: u64,
    indent: u8,
    closer: bool,
    blank: bool,
    weight: u8,
}

/// Lines gathered into one unit.
struct Group {
    first: Unit,
    hash: DefaultHasher,
    len: u64,
    lines: u64,
}

/// Reads both sides of one comparison, so equal lines get equal symbols.
pub(super) struct Reader<'a> {
    opts: &'a Options,
    same_encoding: bool,
    /// Lines to a unit, roughly; a power of two times one.
    group: u64,
    max: usize,
    keys: RandomState,
    symbols: HashMap<(u64, u64), u32>,
    text: Vec<u8>,
}

impl<'a> Reader<'a> {
    pub fn new(opts: &'a Options, same_encoding: bool, group: u64, max: usize) -> Reader<'a> {
        Reader { opts, same_encoding, group, max, keys: RandomState::new(), symbols: HashMap::new(), text: vec![] }
    }

    fn line(&self, start: u64) -> Line {
        Line { start, hash: self.keys.build_hasher(), len: 0, indent: 0, closer: false, blank: true, weight: 0 }
    }

    /// Adds the next segment of `line`, without its newline.
    fn add(&mut self, enc: Enc, line: &mut Line, mut seg: &[u8], first: bool) {
        let o = self.opts;
        // A byte order mark is not text when the two sides encode it differently.
        if !self.same_encoding && line.start == 0 && first {
            seg = &seg[enc.bom(seg)..];
        }
        if first {
            (line.indent, line.closer) = shape(&seg[..seg.len().min(64)]);
        }
        // Equal bytes in one encoding are equal text: no need to decode.
        if self.same_encoding && enc.unit() == 1 && !(o.ignore_space || o.ignore_case || o.ignore_blank) {
            line.hash.write(seg);
            line.len += seg.len() as u64;
            for &c in seg {
                if !c.is_ascii_whitespace() {
                    line.blank = false;
                    line.weight = line.weight.saturating_add(1);
                    if line.weight == u8::MAX {
                        break;
                    }
                }
            }
            return;
        }
        self.text.clear();
        chars(enc, seg, |c, _| {
            if !c.is_ok_and(char::is_whitespace) {
                line.blank = false;
                line.weight = line.weight.saturating_add(1);
            }
            normalize(c, enc, o, &mut self.text);
        });
        line.hash.write(&self.text);
        line.len += self.text.len() as u64;
    }

    fn symbol(&mut self, hash: u64, len: u64) -> u32 {
        let next = self.symbols.len() as u32;
        *self.symbols.entry((hash, len)).or_insert(next)
    }

    fn finish(&mut self, line: Line, eol: u8, number: u64, group: &mut Option<Group>, doc: &mut Doc) {
        let flags = if line.blank { BLANK } else { 0 } | if line.closer { CLOSER } else { 0 };
        let mut unit =
            Unit { start: line.start, line: number, sym: 0, eol, indent: line.indent, weight: line.weight, flags };
        let hash = line.hash.finish();
        if self.group == 1 {
            unit.sym = self.symbol(hash, line.len);
            doc.units.push(unit);
            return;
        }
        let g = group.get_or_insert_with(|| {
            let first = Unit { eol: 0, weight: 0, flags: flags | BLANK, ..unit };
            Group { first, hash: self.keys.build_hasher(), len: 0, lines: 0 }
        });
        if self.opts.ignore_blank && line.blank {
            return;
        }
        g.hash.write_u64(hash);
        g.hash.write_u64(line.len);
        g.hash.write_u8(if self.opts.ignore_eol { 0 } else { eol });
        g.len += line.len;
        g.lines += 1;
        g.first.weight = g.first.weight.saturating_add(line.weight);
        if !line.blank {
            g.first.flags &= !BLANK;
        }
        // Cut by content, so both sides fall into step again after a difference.
        if hash & (self.group - 1) == 0 || g.lines >= 4 * self.group {
            self.close(group, doc);
        }
    }

    fn close(&mut self, group: &mut Option<Group>, doc: &mut Doc) {
        if let Some(g) = group.take() {
            let sym = self.symbol(g.hash.finish(), g.len);
            doc.units.push(Unit { sym, ..g.first });
        }
    }

    /// The lines in `[from.0, to)`; `from` is a line start and its number.
    pub fn read(&mut self, snap: &Snapshot, from: (u64, u64), to: u64, cancel: &AtomicBool) -> Result<Doc, Stop> {
        let (enc, unit) = (snap.enc, snap.enc.unit());
        let cr: &[u8] = match enc {
            Enc::Utf16Le => &[b'\r', 0],
            Enc::Utf16Be => &[0, b'\r'],
            _ => b"\r",
        };
        let mut doc = Doc { units: vec![], end: (to, from.1) };
        let (mut group, mut line, mut number) = (None, None::<Line>, from.1);
        let (mut buf, mut block) = (Vec::new(), Vec::new());
        // `base` is the offset of `buf[0]`.
        let (mut base, mut at) = (from.0, from.0);
        while at < to {
            if cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            let next = (at + STEP).min(to);
            snap.read_into(at, next, &mut block).map_err(Stop::Io)?;
            buf.extend_from_slice(&block);
            at = next;
            let mut i = 0;
            while let Some(n) = enc.after_nth_newline(&buf[i..], 1) {
                let mut seg = &buf[i..i + n - unit];
                let eol = match seg.strip_suffix(cr) {
                    Some(s) => {
                        seg = s;
                        2
                    }
                    None => 1,
                };
                let first = line.is_none();
                let mut l = line.take().unwrap_or_else(|| self.line(base + i as u64));
                self.add(enc, &mut l, seg, first);
                self.finish(l, eol, number, &mut group, &mut doc);
                number += 1;
                i += n;
                if doc.units.len() > self.max {
                    return Err(Stop::TooMany);
                }
            }
            let rest = &buf[i..];
            if !rest.is_empty() && (at == to || rest.len() > SEGMENT) {
                let mut cut = rest.len();
                if at < to {
                    // Keep a character, and a CR before its LF, in one segment.
                    cut -= 8;
                    cut = if enc.mbcs() { enc.step_to(rest, 0, cut) } else { enc.snap(rest, cut) };
                    if rest[..cut].ends_with(cr) {
                        cut -= unit;
                    }
                }
                let first = line.is_none();
                let mut l = line.take().unwrap_or_else(|| self.line(base + i as u64));
                self.add(enc, &mut l, &rest[..cut], first);
                line = Some(l);
                i += cut;
            }
            buf.drain(..i);
            base += i as u64;
        }
        if let Some(l) = line {
            self.finish(l, 0, number, &mut group, &mut doc);
            number += 1;
        }
        self.close(&mut group, &mut doc);
        doc.end.1 = number;
        if doc.units.len() > self.max {
            return Err(Stop::TooMany);
        }
        Ok(doc)
    }
}

/// `(offset, lines before it)` for a shared start, `(length, lines)` for a shared end.
type Ends = ((u64, u64), (u64, u64));

/// Whole lines with equal bytes at the start and at the end of both, less a margin.
pub(super) fn common_ends(a: &Snapshot, b: &Snapshot, cancel: &AtomicBool) -> io::Result<Option<Ends>> {
    let enc = a.enc;
    let mut ends = ((0, 0), (0, 0));
    if cancel.load(Ordering::Relaxed) {
        return Ok(None);
    }
    if enc != b.enc {
        return Ok(Some(ends));
    }
    let shorter = a.len().min(b.len());
    let (mut x, mut y) = (Vec::new(), Vec::new());

    let (mut same, mut newlines) = (0, 0);
    while same < shorter {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = STEP.min(shorter - same);
        a.read_into(same, same + n, &mut x)?;
        b.read_into(same, same + n, &mut y)?;
        let equal = if x == y { x.len() } else { x.iter().zip(&y).take_while(|(p, q)| p == q).count() };
        newlines += enc.count_newlines(&x[..equal]);
        same += equal as u64;
        if (equal as u64) < n {
            break;
        }
    }
    let low = same.saturating_sub(SEGMENT as u64) / 2 * 2;
    a.read_into(low, same, &mut x)?;
    let near = enc.count_newlines(&x);
    // This is a second reading: a file changed under us may disagree with the first.
    if let (Some(skip @ 1..), Some(lines)) = (near.checked_sub(MARGIN), newlines.checked_sub(MARGIN)) {
        if let Some(i) = enc.after_nth_newline(&x, skip) {
            ends.0 = (low + i as u64, lines);
        }
    }

    // In UTF-16 the two ends line up only if both lengths have the same parity.
    let room = if a.len() % enc.unit() as u64 == b.len() % enc.unit() as u64 { shorter - ends.0 .0 } else { 0 };
    let mut same = 0;
    while same < room {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = STEP.min(room - same);
        a.read_into(a.len() - same - n, a.len() - same, &mut x)?;
        b.read_into(b.len() - same - n, b.len() - same, &mut y)?;
        let equal =
            if x == y { x.len() } else { x.iter().rev().zip(y.iter().rev()).take_while(|(p, q)| p == q).count() };
        same += equal as u64;
        if (equal as u64) < n {
            break;
        }
    }
    let mut low = a.len() - same;
    low += low % enc.unit() as u64;
    a.read_into(low, (low + SEGMENT as u64).min(a.len()), &mut x)?;
    let Some(i) = enc.after_nth_newline(&x, MARGIN) else { return Ok(Some(ends)) };
    let start = low + i as u64;
    let (mut at, mut lines, mut open) = (start, 0, false);
    while at < a.len() {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        a.read_into(at, (at + STEP).min(a.len()), &mut x)?;
        lines += enc.count_newlines(&x);
        at += x.len() as u64;
        open = enc.after_last_newline(&x) != Some(x.len());
    }
    ends.1 = (a.len() - start, lines + open as u64);
    Ok(Some(ends))
}
