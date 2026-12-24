//! Markdown and log files.
use super::scan::*;
use super::state::*;
use super::{markup, Class, LOOKAHEAD};

const WORD: usize = 64;

/// In these two languages `SPACE` means: not in the middle of a word.
fn mark(st: &mut State, inside_word: bool) {
    st.set(LINE_START, false);
    st.set(SPACE, !inside_word);
}

/// A run of word characters, which continues in `Mode::Word` when it is long.
fn run_word(cx: &Cx, st: &mut State, i: usize, class: impl Fn(&[u16]) -> Class) -> Token {
    let end = cx.run_of(i + cx.width(i), WORD - 2, is_word).max(i + 1);
    mark(st, true);
    if end - i >= WORD - 2 && is_word(cx.at(end)) {
        st.mode = Mode::Word(Class::Plain);
        return (end - i, Class::Plain);
    }
    (end - i, class(&cx.buf[i..end]))
}

fn url_part(c: u16) -> bool {
    c > 32 && !is_blank(c) && !is_one_of(c, "<>\"")
}

fn url(cx: &Cx, st: &mut State, i: usize) -> Option<Token> {
    if !(cx.starts(i, "http://") || cx.starts(i, "https://")) {
        return None;
    }
    let end = cx.run_of(i, LOOKAHEAD, url_part);
    mark(st, false);
    if url_part(cx.at(end)) && end - i == LOOKAHEAD {
        st.mode = Mode::Word(Class::Link);
    }
    Some((end - i, Class::Link))
}

pub(super) fn markdown(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    match st.mode {
        Mode::Line(class) => return line(cx, st, class, i, false),
        Mode::MarkupComment => return markup::until(cx, st, i, "-->", Class::Comment),
        Mode::Word(Class::Link) => return word_rest(cx, st, Class::Link, i, url_part),
        Mode::Word(class) => return word_rest(cx, st, class, i, is_word),
        Mode::Fence { tilde, len } => {
            if st.has(LINE_START) {
                if is_blank(c) {
                    return blank(cx, st, i);
                }
                let fence = if tilde { b'~' } else { b'`' } as u16;
                let end = cx.run_of(i, 255, |u| u == fence);
                st.set(LINE_START, false);
                if end - i >= len as usize && cx.eol(cx.blanks(end, i + LOOKAHEAD)) {
                    st.mode = Mode::Normal;
                    return (end - i, Class::String);
                }
            }
            return line(cx, st, Class::String, i, false);
        }
        _ => st.mode = Mode::Normal,
    }
    if is_blank(c) {
        return blank(cx, st, i);
    }
    let next = cx.at(i + 1);
    let ends = |cx: &Cx, j: usize| cx.eol(j) || is_blank(cx.at(j));
    if st.has(LINE_START) {
        let same = cx.run_of(i, 255, |u| u == c) - i;
        if c == b'#' as u16 && same <= 6 && ends(cx, i + same) {
            mark(st, false);
            st.mode = Mode::Line(Class::Heading);
            return line(cx, st, Class::Heading, i, false);
        }
        if (c == b'`' as u16 || c == b'~' as u16) && same >= 3 {
            mark(st, false);
            st.mode = Mode::Fence { tilde: c == b'~' as u16, len: same as u8 };
            return (same, Class::String);
        }
        if c == b'>' as u16 {
            return begin_line(cx, st, Class::Comment, i);
        }
        if is_one_of(c, "-*_") && same >= 3 && cx.eol(cx.blanks(i + same, i + LOOKAHEAD)) {
            mark(st, false);
            return (same, Class::Operator);
        }
        if is_one_of(c, "-*+") && ends(cx, i + 1) {
            mark(st, false);
            return (1, Class::Operator);
        }
        if is_digit(c) {
            let end = cx.run_of(i, 9, is_digit);
            if (cx.is(end, b'.') || cx.is(end, b')')) && ends(cx, end + 1) {
                mark(st, false);
                return (end + 1 - i, Class::Operator);
            }
        }
    }
    if c == b'\\' as u16 && next < 0x80 && next > 32 && !is_word(next) {
        mark(st, false);
        return (2, Class::Escape);
    }
    if c == b'`' as u16 {
        let ticks = cx.run_of(i, 8, |u| u == c) - i;
        mark(st, false);
        // It ends at the next run of as many backticks.
        let mut from = i + ticks;
        while let Some(j) = cx.find(0, from, |u| u == b'`' as u16).filter(|&j| j + ticks <= i + LOOKAHEAD) {
            let run = cx.run_of(j, 8, |u| u == c) - j;
            if run == ticks {
                return (j + ticks - i, Class::String);
            }
            from = j + run;
        }
        return (ticks, Class::Plain);
    }
    if c == b'*' as u16 || c == b'_' as u16 && st.has(SPACE | LINE_START) {
        let m = 1 + (next == c) as usize;
        if !ends(cx, i + m) && cx.at(i + m) != c {
            let slot = if c == b'*' as u16 { 1 } else { 2 };
            if let Some(j) = cx.find(slot, i + m + 1, |u| u == c) {
                if !is_blank(cx.at(j - 1)) && (m == 1 || cx.at(j + 1) == c) && j + m <= i + LOOKAHEAD {
                    mark(st, false);
                    return (j + m - i, Class::Emphasis);
                }
            }
        }
        mark(st, false);
        return (m, Class::Plain);
    }
    let image = c == b'!' as u16 && next == b'[' as u16;
    if c == b'[' as u16 || image {
        let text = i + 1 + image as usize;
        if let Some(j) = cx.find(3, text, |u| u == b']' as u16).filter(|&j| j + 2 < i + LOOKAHEAD && cx.is(j + 1, b'(')) {
            if let Some(k) = cx.find(4, j + 2, |u| u == b')' as u16).filter(|&k| k < i + LOOKAHEAD) {
                mark(st, false);
                return (k + 1 - i, Class::Link);
            }
        }
    }
    if cx.starts(i, "<!--") {
        mark(st, false);
        st.mode = Mode::MarkupComment;
        return (4, Class::Comment);
    }
    if c == b'h' as u16 {
        if let Some(t) = url(cx, st, i) {
            return t;
        }
    }
    // `_` belongs to words here.
    if is_word(c) {
        return run_word(cx, st, i, |_| Class::Plain);
    }
    mark(st, false);
    (cx.width(i), Class::Plain)
}

fn level(w: &[u16]) -> Class {
    let is = |names: &[&str]| names.iter().any(|n| n.len() == w.len() && n.bytes().zip(w).all(|(a, &b)| a as u16 == b));
    if is(&["ERROR", "FATAL", "SEVERE", "CRITICAL", "ERR"]) {
        Class::Error
    } else if is(&["WARN", "WARNING"]) {
        Class::Warning
    } else if is(&["INFO", "NOTICE"]) {
        Class::Keyword
    } else if is(&["DEBUG", "TRACE", "VERBOSE"]) {
        Class::Comment
    } else {
        Class::Plain
    }
}

pub(super) fn log(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    match st.mode {
        Mode::Word(Class::Link) => return word_rest(cx, st, Class::Link, i, url_part),
        Mode::Word(class) => return word_rest(cx, st, class, i, is_word),
        // Dates, times and addresses are numbers as a whole.
        Mode::Number { .. } => return number(cx, st, i, "-/:+"),
        _ => st.mode = Mode::Normal,
    }
    if is_blank(c) {
        return blank(cx, st, i);
    }
    if c == b'"' as u16 {
        mark(st, false);
        return match cx.find(0, i + 1, |u| u == b'"' as u16).filter(|&j| j < i + LOOKAHEAD) {
            Some(j) => (j + 1 - i, Class::String),
            None => (1, Class::Plain),
        };
    }
    if is_digit(c) {
        return number_start(cx, st, i);
    }
    if c == b'h' as u16 {
        if let Some(t) = url(cx, st, i) {
            return t;
        }
    }
    if is_word(c) {
        return run_word(cx, st, i, level);
    }
    mark(st, false);
    (cx.width(i), Class::Plain)
}
