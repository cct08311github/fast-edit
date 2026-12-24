//! Languages whose lines are read by their first characters: batch files, YAML and INI.
use super::lang::{Def, Lang};
use super::scan::*;
use super::state::*;
use super::{Class, LOOKAHEAD};

/// Longest word that is looked up.
const WORD: usize = 64;

/// A word of the characters satisfying `part`, coloured by `class`.
fn word(cx: &Cx, st: &mut State, i: usize, part: impl Fn(u16) -> bool, class: impl Fn(&[u16]) -> Class) -> Token {
    let end = cx.run_of(i + cx.width(i), WORD - 2, &part).max(i + 1);
    token(st, true);
    if part(cx.at(end)) && end - i >= WORD - 2 {
        st.mode = Mode::Word(Class::Plain);
        return (end - i, Class::Plain);
    }
    (end - i, class(&cx.buf[i..end]))
}

fn quoted(cx: &Cx, st: &mut State, i: usize) -> Token {
    let mut j = i;
    while j < cx.n && cx.buf[j] != 13 {
        if cx.is(j, b'"') {
            st.mode = Mode::Normal;
            return (j + 1 - i, Class::String);
        }
        j += cx.width(j);
    }
    (j - i, Class::String)
}

pub(super) fn batch(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    match st.mode {
        // An unbalanced quote is allowed and ends with its line.
        Mode::Str(_) => return quoted(cx, st, i),
        Mode::Line(class) => return line(cx, st, class, i, false),
        Mode::Word(class) => return word_rest(cx, st, class, i, is_word),
        Mode::Number { .. } => return number(cx, st, i, ""),
        _ => st.mode = Mode::Normal,
    }
    if is_blank(c) {
        return blank(cx, st, i);
    }
    if st.has(LINE_START) {
        if c == b'@' as u16 {
            return (1, Class::Operator);
        }
        if cx.starts(i, "::") || cx.starts_ci(i, "rem") && (cx.eol(i + 3) || is_blank(cx.at(i + 3))) {
            return begin_line(cx, st, Class::Comment, i);
        }
        if c == b':' as u16 {
            return begin_line(cx, st, Class::Tag, i);
        }
    }
    if c == b'"' as u16 {
        token(st, true);
        st.mode = Mode::Str(Str::new(b'"', 0));
        return (1, Class::String);
    }
    if c == b'%' as u16 || c == b'!' as u16 {
        if let Some(len) = batch_variable(cx, i) {
            token(st, true);
            return (len, Class::Variable);
        }
    }
    if c == b'^' as u16 && !cx.eol(i + 1) {
        token(st, true);
        return (1 + cx.width(i + 1), Class::Escape);
    }
    if is_digit(c) {
        return number_start(cx, st, i);
    }
    if is_word(c) {
        return word(cx, st, i, is_word, |w| Lang::Batch.word(w).unwrap_or(Class::Plain));
    }
    token(st, false);
    // A command may follow these.
    if is_one_of(c, "&|(") {
        st.set(LINE_START, true);
    }
    (1, if c < 0x80 { Class::Operator } else { Class::Plain })
}

/// `%name%`, `!name!`, `%1`, `%*`, `%%i` and `%~dp0`.
fn batch_variable(cx: &Cx, i: usize) -> Option<usize> {
    let c = cx.at(i);
    if c == b'%' as u16 {
        let next = cx.at(i + 1);
        if next == b'%' as u16 {
            return Some(if is_letter(cx.at(i + 2)) { 3 } else { 2 });
        }
        if next == b'~' as u16 {
            return Some(cx.run_of(i + 2, 16, is_word) - i);
        }
        if is_digit(next) || next == b'*' as u16 {
            return Some(2);
        }
    }
    let end = cx.run_of(i + 1, WORD, |u| u != c && u != b'"' as u16 && u != 13);
    (cx.at(end) == c && end > i + 1 && !is_blank(cx.at(i + 1))).then(|| end + 1 - i)
}

fn yaml_part(c: u16) -> bool {
    !is_blank(c) && !is_one_of(c, ",[]{}") && c != 13
}

/// Where the `:` of a key that starts at `i` is.
fn colon(cx: &mut Cx, i: usize) -> Option<usize> {
    let end = i + LOOKAHEAD;
    let mut from = i;
    while let Some(j) = cx.find(0, from, |u| u == b':' as u16 || u == b'#' as u16).filter(|&j| j < end) {
        if cx.is(j, b':') && (cx.eol(j + 1) || is_blank(cx.at(j + 1))) {
            return Some(j);
        }
        if cx.is(j, b'#') && j > 0 && is_blank(cx.at(j - 1)) {
            break;
        }
        from = j + 1;
    }
    None
}

pub(super) fn yaml(cx: &mut Cx, def: &Def, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    match st.mode {
        Mode::Str(s) => return string(cx, st, s, i),
        Mode::Line(class) => return line(cx, st, class, i, false),
        Mode::Word(class) => return word_rest(cx, st, class, i, yaml_part),
        Mode::Block(outer) => {
            if st.has(LINE_START) {
                if is_blank(c) {
                    let t = blank(cx, st, i);
                    st.indent = st.indent.saturating_add(t.0 as u16);
                    return t;
                }
                if st.indent <= outer {
                    st.mode = Mode::Normal;
                    return (0, Class::Plain);
                }
                st.set(LINE_START, false);
            }
            return line(cx, st, Class::String, i, false);
        }
        _ => st.mode = Mode::Normal,
    }
    if is_blank(c) {
        let t = blank(cx, st, i);
        if st.has(LINE_START) {
            st.indent = st.indent.saturating_add(t.0 as u16);
        }
        return t;
    }
    if c == b'#' as u16 && st.has(SPACE | LINE_START) {
        return begin_line(cx, st, Class::Comment, i);
    }
    let ends = |cx: &Cx, j: usize| cx.eol(j) || is_blank(cx.at(j));
    if st.has(LINE_START) && (cx.starts(i, "---") || cx.starts(i, "...")) && ends(cx, i + 3) {
        token(st, false);
        return (3, Class::Preprocessor);
    }
    let key = st.has(KEY_POS);
    if key && (c == b'-' as u16 || c == b'?' as u16) && ends(cx, i + 1) {
        st.set(LINE_START | SPACE, false);
        return (1, Class::Operator);
    }
    if c == b'"' as u16 || c == b'\'' as u16 {
        let mut s = def.strings[(c == b'\'' as u16) as usize].1;
        let close = cx.find(if c == b'"' as u16 { 1 } else { 2 }, i + 1, |u| u == c);
        let limit = i + LOOKAHEAD;
        if key && close.is_some_and(|j| j + 1 < limit && cx.is(cx.blanks(j + 1, limit), b':')) {
            s.class = Class::Key;
        }
        return open(cx, st, s, i, 1);
    }
    if is_one_of(c, "&*!") && !ends(cx, i + 1) {
        token(st, true);
        let class = if c == b'!' as u16 { Class::Type } else { Class::Variable };
        return (cx.run_of(i + 1, WORD, yaml_part) - i, class);
    }
    if (c == b'|' as u16 || c == b'>' as u16) && !key {
        let header = cx.run_of(i + 1, 4, |u| is_digit(u) || is_one_of(u, "+-"));
        let after = cx.blanks(header, i + LOOKAHEAD);
        if cx.eol(after) || cx.is(after, b'#') {
            st.pending = Pending::Block(st.indent);
            token(st, false);
            return (header - i, Class::Operator);
        }
    }
    if is_one_of(c, ",[]{}") {
        token(st, false);
        st.set(KEY_POS, is_one_of(c, ",{"));
        return (1, Class::Operator);
    }
    if c == b':' as u16 && ends(cx, i + 1) {
        token(st, false);
        return (1, Class::Operator);
    }
    if key {
        if let Some(j) = colon(cx, i) {
            token(st, true);
            return (j - i, Class::Key);
        }
    }
    word(cx, st, i, yaml_part, |w| scalar(Lang::Yaml, w))
}

/// The colour of a value written without quotes.
fn scalar(lang: Lang, w: &[u16]) -> Class {
    let digit = w.iter().any(|&c| is_digit(c));
    let numeric = w.iter().all(|&c| is_digit(c) || is_one_of(c, "+-._:eExXabcdfABCDF"));
    if digit && numeric && !w.first().is_some_and(|&c| is_letter(c)) {
        return Class::Number;
    }
    lang.word(w).unwrap_or(Class::Plain)
}

pub(super) fn ini(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    match st.mode {
        // Only a value goes on after a trailing backslash.
        Mode::Line(class) => return line(cx, st, class, i, class == Class::Plain),
        _ => st.mode = Mode::Normal,
    }
    if is_blank(c) {
        return blank(cx, st, i);
    }
    let separator = |u: u16| u == b'=' as u16 || u == b':' as u16;
    if st.has(LINE_START) {
        if is_one_of(c, ";#!") {
            return begin_line(cx, st, Class::Comment, i);
        }
        if c == b'[' as u16 {
            return begin_line(cx, st, Class::Tag, i);
        }
        if let Some(mut j) = cx.find(0, i, separator) {
            while j > i && is_blank(cx.at(j - 1)) {
                j -= 1;
            }
            token(st, false);
            if j > i {
                return (j - i, Class::Key);
            }
        }
    } else if separator(c) && !st.has(VALUE) {
        token(st, true);
        return (1, Class::Operator);
    }
    // A value that is one number or one word such as `true`.
    let end = cx.run_of(i, WORD, |u| !is_blank(u) && u != 13);
    if st.has(VALUE) && cx.eol(cx.blanks(end, i + LOOKAHEAD)) && end > i {
        let class = scalar(Lang::Ini, &cx.buf[i..end]);
        if class != Class::Plain {
            token(st, false);
            return (end - i, class);
        }
    }
    token(st, false);
    st.mode = Mode::Line(Class::Plain);
    line(cx, st, Class::Plain, i, true)
}
