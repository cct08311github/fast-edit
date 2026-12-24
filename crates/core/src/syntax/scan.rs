//! The loop over a row and the pieces shared by the language rules.
use super::lang::{Kind, Lang};
use super::state::*;
use super::{code, lines, markup, prose, Class, Span, LOOKAHEAD};
use std::borrow::Cow;

/// The row followed by its lookahead.
pub(super) struct Cx<'a> {
    pub buf: &'a [u16],
    /// Length of the row itself.
    pub n: usize,
    memo: [Memo; 5],
    /// Found by the markup rules.
    pub end_tag: Option<usize>,
}

#[derive(Clone, Copy, Default)]
struct Memo {
    from: usize,
    /// Everything in `from..to` has been looked at.
    to: usize,
    hit: Option<usize>,
}

/// A step consumes this many units (perhaps reaching into the lookahead) in one colour.
pub(super) type Token = (usize, Class);

pub(super) fn is_blank(c: u16) -> bool {
    matches!(c, 0x20 | 0x09 | 0x0B | 0x0C | 0xA0 | 0x3000 | 0xFEFF)
}
pub(super) fn is_digit(c: u16) -> bool {
    matches!(c, 0x30..=0x39)
}
pub(super) fn is_letter(c: u16) -> bool {
    matches!(c, 0x41..=0x5A | 0x61..=0x7A)
}
/// Letters, digits, `_` and everything outside ASCII that is not a blank or punctuation.
pub(super) fn is_word(c: u16) -> bool {
    if c < 0x80 {
        is_letter(c) || is_digit(c) || c == b'_' as u16
    } else {
        !matches!(c, 0x80..=0xBF | 0x2000..=0x2BFF | 0x3000..=0x303F | 0xFEFF | 0xFF01..=0xFF0F | 0xFF1A..=0xFF20 | 0xFFFD)
    }
}
pub(super) fn is_one_of(c: u16, set: &str) -> bool {
    c < 0x80 && set.as_bytes().contains(&(c as u8))
}
pub(super) fn lower(c: u16) -> u16 {
    if matches!(c, 0x41..=0x5A) { c + 32 } else { c }
}

impl Cx<'_> {
    /// Zero past the end.
    pub fn at(&self, i: usize) -> u16 {
        self.buf.get(i).copied().unwrap_or(0)
    }
    pub fn is(&self, i: usize, c: u8) -> bool {
        self.at(i) == c as u16
    }
    /// Nothing but perhaps a carriage return is left of the line.
    pub fn eol(&self, i: usize) -> bool {
        i >= self.buf.len() || i + 1 == self.buf.len() && self.buf[i] == 13
    }
    pub fn starts(&self, i: usize, lit: &str) -> bool {
        lit.bytes().enumerate().all(|(k, c)| self.at(i + k) == c as u16)
    }
    /// `lit` must be lower case.
    pub fn starts_ci(&self, i: usize, lit: &str) -> bool {
        lit.bytes().enumerate().all(|(k, c)| lower(self.at(i + k)) == c as u16)
    }
    /// Units of the character at `i`: two for a surrogate pair.
    pub fn width(&self, i: usize) -> usize {
        let pair = matches!(self.at(i), 0xD800..=0xDBFF) && matches!(self.at(i + 1), 0xDC00..=0xDFFF);
        1 + pair as usize
    }
    pub fn blanks(&self, mut i: usize, limit: usize) -> usize {
        while i < limit && is_blank(self.at(i)) {
            i += 1;
        }
        i
    }
    /// The first position in `i..i + LOOKAHEAD` that satisfies `f`. One `slot` must
    /// always be used with the same `f`; repeated searches then stay linear in all.
    pub fn find(&mut self, slot: usize, i: usize, f: impl Fn(u16) -> bool) -> Option<usize> {
        let end = self.buf.len().min(i + LOOKAHEAD);
        let m = &mut self.memo[slot];
        if i < m.from || i > m.to {
            *m = Memo { from: i, to: i, hit: None };
        }
        if m.hit.is_some_and(|h| h < i) {
            *m = Memo { from: i, to: i, hit: None };
        }
        if m.hit.is_none() {
            while m.to < end {
                if f(self.buf[m.to]) {
                    m.hit = Some(m.to);
                    break;
                }
                m.to += 1;
            }
        }
        m.hit.filter(|&h| h < end)
    }
    /// End of the run of units satisfying `f`, looking at most `max` units ahead.
    pub fn run_of(&self, i: usize, max: usize, f: impl Fn(u16) -> bool) -> usize {
        let end = self.buf.len().min(i + max);
        let mut j = i;
        while j < end && f(self.buf[j]) {
            j += 1;
        }
        j
    }
}

pub(super) fn hash(units: &[u16]) -> u32 {
    units.iter().fold(0x811C_9DC5, |h, &c| (h ^ c as u32).wrapping_mul(0x0100_0193))
}

fn push(spans: &mut Vec<Span>, start: usize, end: usize, class: Class) {
    match spans.last_mut() {
        Some(s) if s.class == class => s.end = end as u32,
        _ => spans.push(Span { start: start as u32, end: end as u32, class }),
    }
}

pub(super) fn run(
    lang: Lang,
    mut st: State,
    text: &[u16],
    rest: &[u16],
    ends_line: bool,
    mut spans: Option<&mut Vec<Span>>,
) -> State {
    let buf: Cow<[u16]> = if rest.is_empty() { Cow::Borrowed(text) } else { Cow::Owned([text, rest].concat()) };
    let mut cx = Cx { buf: &buf, n: text.len(), memo: Default::default(), end_tag: None };
    if let Some(s) = spans.as_deref_mut() {
        s.clear();
    }
    let def = lang.def();
    let mut i = 0;
    if st.skip > 0 {
        i = cx.n.min(st.skip as usize);
        st.skip -= i as u16;
        if let Some(s) = spans.as_deref_mut().filter(|_| i > 0) {
            push(s, 0, i, st.skip_class);
        }
        if st.skip == 0 {
            st.skip_class = Class::Plain;
        }
    }
    while i < cx.n {
        let c = cx.buf[i];
        // A carriage return is normally part of the line break.
        let (len, class) = if c == 13 {
            (1, carriage_return(&mut st))
        } else {
            match def.kind {
                Kind::Plain => (cx.n - i, Class::Plain),
                Kind::Code => code::step(&mut cx, lang, &mut st, i),
                Kind::Markup { html } => markup::step(&mut cx, html, &mut st, i),
                Kind::Batch => lines::batch(&mut cx, &mut st, i),
                Kind::Yaml => lines::yaml(&mut cx, def, &mut st, i),
                Kind::Ini => lines::ini(&mut cx, &mut st, i),
                Kind::Markdown => prose::markdown(&mut cx, &mut st, i),
                Kind::Log => prose::log(&mut cx, &mut st, i),
            }
        };
        // A step that only leaves a mode consumes nothing.
        if len == 0 {
            continue;
        }
        let mut end = i + len;
        // A step that stops at its longest reach may land inside a surrogate pair.
        if cx.width(end - 1) == 2 {
            end += 1;
        }
        if let Some(s) = spans.as_deref_mut() {
            push(s, i, end.min(cx.n), class);
        }
        if end > cx.n {
            st.skip = (end - cx.n) as u16;
            st.skip_class = class;
        }
        i = end;
    }
    if ends_line {
        st.end_line();
    }
    st
}

/// It takes the colour of what it is in and leaves that open; a word or number ends.
fn carriage_return(st: &mut State) -> Class {
    match st.mode {
        Mode::Str(s) => s.class,
        Mode::Comment { doc: true, .. } => Class::DocComment,
        Mode::Comment { .. } | Mode::MarkupComment => Class::Comment,
        Mode::Line(class) => class,
        Mode::QQuote(_) | Mode::RawHash(_) | Mode::RawTag | Mode::Regex { .. } | Mode::CData => Class::String,
        Mode::HereDoc { .. } | Mode::Fence { .. } | Mode::Block(_) => Class::String,
        Mode::Instruction | Mode::Declaration => Class::Preprocessor,
        Mode::Word(_) | Mode::Number { .. } => {
            st.mode = Mode::Normal;
            Class::Plain
        }
        Mode::Normal | Mode::Tag => Class::Plain,
    }
}

/// A blank or a run of them.
pub(super) fn blank(cx: &Cx, st: &mut State, i: usize) -> Token {
    st.set(SPACE, true);
    (cx.blanks(i + 1, cx.n) - i, Class::Plain)
}

/// Marks that a token other than blanks was read.
pub(super) fn token(st: &mut State, value: bool) {
    st.set(LINE_START | SPACE | KEY_POS, false);
    st.set(VALUE, value);
}

/// Opens a quoted text of `len` units.
pub(super) fn open(cx: &Cx, st: &mut State, s: Str, i: usize, len: usize) -> Token {
    token(st, true);
    st.mode = Mode::Str(s);
    // A one-line string that is opened as the last thing on its line is never closed.
    let class = if !s.has(MULTILINE) && cx.eol(i + len) { Class::Error } else { s.class };
    (len, class)
}

/// One step inside a quoted text.
pub(super) fn string(cx: &mut Cx, st: &mut State, s: Str, i: usize) -> Token {
    let c = cx.buf[i];
    let close = s.close as u16;
    let after = |st: &mut State| {
        st.mode = if s.has(IN_TAG) { Mode::Tag } else { Mode::Normal };
        st.set(SPACE, false);
    };
    if c == close {
        if s.has(HERE) {
            if st.has(LINE_START) && cx.is(i + 1, b'@') {
                after(st);
                token(st, true);
                return (2, s.class);
            }
        } else if s.count > 1 {
            if cx.at(i + 1) == close && cx.at(i + 2) == close {
                after(st);
                return (3, s.class);
            }
        } else if s.has(DOUBLED) && cx.at(i + 1) == close {
            st.set(LINE_START, false);
            return (2, Class::Escape);
        } else {
            after(st);
            return (1, s.class);
        }
    }
    st.set(LINE_START, false);
    let escape = s.has(BACKSLASH | RAW_BACKSLASH) && c == b'\\' as u16 || s.has(BACKTICK) && c == b'`' as u16;
    if escape {
        let class = if s.has(RAW_BACKSLASH) { s.class } else { Class::Escape };
        if cx.eol(i + 1) {
            st.set(CONTINUED, true);
            return (1, class);
        }
        return (1 + cx.width(i + 1), class);
    }
    if s.has(BRACE) && (c == b'{' as u16 || c == b'}' as u16) {
        if cx.at(i + 1) == c && s.count == 1 {
            return (2, Class::Escape);
        }
        if c == b'{' as u16 && st.push(s, false) {
            return (1, Class::Operator);
        }
    }
    if c == b'$' as u16 {
        let next = cx.at(i + 1);
        if s.has(DOLLAR_BRACE) && next == b'{' as u16 && st.push(s, false) {
            return (2, Class::Operator);
        }
        if s.has(DOLLAR_PAREN) && next == b'(' as u16 && st.push(s, true) {
            return (2, Class::Operator);
        }
        if s.has(VARS) {
            if let Some(len) = variable(cx, i) {
                return (len, Class::Variable);
            }
        }
    }
    // Plain content, as much of it as possible at once.
    let special = |c: u16| {
        c == close
            || c == 13
            || c == b'\\' as u16
            || c == b'`' as u16
            || c == b'$' as u16
            || c == b'{' as u16
            || c == b'}' as u16
    };
    let mut j = i + cx.width(i);
    while j < cx.n && !special(cx.buf[j]) {
        j += cx.width(j);
    }
    if !s.has(MULTILINE) && cx.eol(j) {
        // The last character of an unclosed one-line string shows the mistake.
        let mut last = j - 1;
        if last > i && matches!(cx.buf[last], 0xDC00..=0xDFFF) && matches!(cx.buf[last - 1], 0xD800..=0xDBFF) {
            last -= 1;
        }
        if last > i {
            return (last - i, s.class);
        }
        return (j - i, Class::Error);
    }
    (j - i, s.class)
}

/// `$name`, `${name}`, `$1`, `$?` and PowerShell's `$env:name`.
pub(super) fn variable(cx: &Cx, i: usize) -> Option<usize> {
    let c = cx.at(i + 1);
    if c == b'{' as u16 {
        let end = cx.run_of(i + 2, 64, |c| c != b'}' as u16 && c != b'"' as u16);
        return cx.is(end, b'}').then_some(end + 1 - i);
    }
    if is_word(c) {
        let mut end = cx.run_of(i + 1, 64, is_word);
        if cx.is(end, b':') && is_word(cx.at(end + 1)) {
            end = cx.run_of(end + 1, 64, is_word);
        }
        return Some(end - i);
    }
    is_one_of(c, "#?@*!$").then_some(2)
}

/// One step inside a block comment.
pub(super) fn comment(cx: &Cx, st: &mut State, i: usize, pair: (&str, &str), nested: bool) -> Token {
    let Mode::Comment { doc, depth } = st.mode else { unreachable!("not in a comment") };
    let class = if doc { Class::DocComment } else { Class::Comment };
    let (open, close) = pair;
    let mut j = i;
    let (first_close, first_open) = (close.as_bytes()[0] as u16, open.as_bytes()[0] as u16);
    while j < cx.n {
        let c = cx.buf[j];
        if c == 13 {
            break;
        }
        if c == first_close && cx.starts(j, close) {
            if depth > 1 {
                st.mode = Mode::Comment { doc, depth: depth - 1 };
            } else {
                st.mode = Mode::Normal;
            }
            return (j + close.len() - i, class);
        }
        if nested && c == first_open && cx.starts(j, open) {
            // Past 255 levels the count stops, and the comment ends early.
            st.mode = Mode::Comment { doc, depth: depth.saturating_add(1) };
            return (j + open.len() - i, class);
        }
        j += 1;
    }
    (j - i, class)
}

/// The rest of the row in one colour.
pub(super) fn line(cx: &Cx, st: &mut State, class: Class, i: usize, continues: bool) -> Token {
    let mut j = i;
    while j < cx.n && cx.buf[j] != 13 {
        j += 1;
    }
    if continues && j > i && cx.buf[j - 1] == b'\\' as u16 && cx.eol(j) {
        st.set(CONTINUED, true);
    }
    (j - i, class)
}

pub(super) fn begin_line(cx: &Cx, st: &mut State, class: Class, i: usize) -> Token {
    token(st, false);
    st.mode = Mode::Line(class);
    line(cx, st, class, i, false)
}

/// Starts a number at `i`, which holds a digit or a `.` before one.
pub(super) fn number_start(cx: &Cx, st: &mut State, i: usize) -> Token {
    token(st, true);
    let hex = cx.is(i, b'0') && matches!(cx.at(i + 1), 0x58 | 0x78);
    st.mode = Mode::Number { hex, exponent: false };
    (if hex { 2 } else { 1 }, Class::Number)
}

/// Digits, suffixes and units. `extra` lists further characters that belong to it.
pub(super) fn number(cx: &Cx, st: &mut State, i: usize, extra: &str) -> Token {
    let Mode::Number { hex, mut exponent } = st.mode else { unreachable!("not in a number") };
    let mut j = i;
    while j < cx.n {
        let c = cx.buf[j];
        let part = c < 0x80 && is_word(c)
            || c == b'.' as u16 && !cx.is(j + 1, b'.') && !(j > 0 && cx.is(j - 1, b'.'))
            || exponent && (c == b'+' as u16 || c == b'-' as u16) && is_digit(cx.at(j + 1))
            || is_one_of(c, extra) && (c != b'\'' as u16 || is_word(cx.at(j + 1)));
        if !part {
            st.mode = Mode::Normal;
            break;
        }
        exponent = if hex { matches!(c, 0x50 | 0x70) } else { matches!(c, 0x45 | 0x65) };
        j += 1;
    }
    if matches!(st.mode, Mode::Number { .. }) {
        st.mode = Mode::Number { hex, exponent };
    }
    (j - i, Class::Number)
}

/// The rest of a word too long to be looked up.
pub(super) fn word_rest(cx: &Cx, st: &mut State, class: Class, i: usize, part: impl Fn(u16) -> bool) -> Token {
    let mut j = i;
    while j < cx.n && part(cx.buf[j]) {
        j += 1;
    }
    if j < cx.n {
        st.mode = Mode::Normal;
    }
    (j - i, class)
}
