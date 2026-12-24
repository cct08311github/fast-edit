//! XML and HTML. The inside of `<script>` and `<style>` is handed to the
//! JavaScript and CSS rules; a `type` or `lang` attribute does not change that.
use super::lang::Lang;
use super::scan::*;
use super::state::*;
use super::{code, Class};

/// Longest tag or attribute name that is read in one step.
const NAME: usize = 64;

fn name_part(c: u16) -> bool {
    is_word(c) || is_one_of(c, "-.:")
}

fn name(cx: &Cx, st: &mut State, from: usize, i: usize, class: Class) -> Token {
    token(st, false);
    let end = cx.run_of(from, NAME, name_part);
    if end - from == NAME && name_part(cx.at(end)) {
        st.mode = match st.mode {
            // The tag goes on after its long name; only the name is remembered.
            Mode::Tag => Mode::Tag,
            _ => Mode::Word(class),
        };
    }
    (end - i, class)
}

/// Where the end tag of the embedded script or style sheet starts, or the row's end.
fn end_tag(cx: &mut Cx, st: &State, i: usize) -> usize {
    let tag = if st.embed == Embed::Script { "script" } else { "style" };
    // The answer holds for every step up to it.
    if let Some(end) = cx.end_tag.filter(|&e| e >= i) {
        return end;
    }
    let found = (i..cx.n).find(|&j| {
        cx.is(j, b'<') && cx.is(j + 1, b'/') && cx.starts_ci(j + 2, tag) && !is_word(cx.at(j + 2 + tag.len()))
    });
    let end = found.unwrap_or(cx.n);
    cx.end_tag = Some(end);
    end
}

/// Runs the script or style rules up to the end tag, which ends them wherever it
/// is, even inside one of their strings or comments.
fn embedded(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let end = end_tag(cx, st, i);
    if end == i && end < cx.n {
        let len = if st.embed == Embed::Script { 8 } else { 7 };
        st.drop_frames(0);
        (st.embed, st.pending, st.braces, st.tag, st.tag_len) = (Embed::None, Pending::None, 0, 0, 0);
        st.mode = Mode::Tag;
        token(st, false);
        return (len, Class::Tag);
    }
    let lang = if st.embed == Embed::Script { Lang::JavaScript } else { Lang::Css };
    let n = std::mem::replace(&mut cx.n, end);
    let t = code::step(cx, lang, st, i);
    cx.n = n;
    t
}

/// Looks for `end`, which closes the construct.
pub(super) fn until(cx: &Cx, st: &mut State, i: usize, end: &str, class: Class) -> Token {
    let mut j = i;
    while j < cx.n && cx.buf[j] != 13 {
        if cx.starts(j, end) {
            st.mode = Mode::Normal;
            return (j + end.len() - i, class);
        }
        j += cx.width(j);
    }
    (j - i, class)
}

pub(super) fn step(cx: &mut Cx, html: bool, st: &mut State, i: usize) -> Token {
    if st.embed != Embed::None {
        return embedded(cx, st, i);
    }
    match st.mode {
        Mode::MarkupComment => until(cx, st, i, "-->", Class::Comment),
        Mode::CData => until(cx, st, i, "]]>", Class::String),
        Mode::Instruction => until(cx, st, i, "?>", Class::Preprocessor),
        Mode::Declaration => until(cx, st, i, ">", Class::Preprocessor),
        Mode::Str(s) => string(cx, st, s, i),
        Mode::Word(class) => {
            let t = word_rest(cx, st, class, i, name_part);
            if st.mode == Mode::Normal {
                st.mode = Mode::Tag;
            }
            t
        }
        Mode::Tag => in_tag(cx, st, i),
        _ => text(cx, html, st, i),
    }
}

fn in_tag(cx: &mut Cx, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    if is_blank(c) {
        return blank(cx, st, i);
    }
    let empty = c == b'/' as u16 && cx.is(i + 1, b'>');
    if c == b'>' as u16 || empty {
        st.mode = Mode::Normal;
        st.embed = if empty { Embed::None } else { st.opening };
        st.opening = Embed::None;
        token(st, false);
        return (1 + empty as usize, Class::Tag);
    }
    if c == b'"' as u16 || c == b'\'' as u16 {
        let s = Str::new(c as u8, MULTILINE | IN_TAG);
        return open(cx, st, s, i, 1);
    }
    if c == b'=' as u16 {
        token(st, true);
        return (1, Class::Operator);
    }
    if st.has(VALUE) {
        // An unquoted value.
        let end = cx.run_of(i, NAME, |u| !is_blank(u) && !is_one_of(u, ">\"'=") && u != 13);
        token(st, end - i == NAME);
        return ((end - i).max(1), Class::String);
    }
    if name_part(c) {
        return name(cx, st, i, i, Class::Attribute);
    }
    token(st, false);
    (cx.width(i), Class::Plain)
}

fn text(cx: &mut Cx, html: bool, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    st.mode = Mode::Normal;
    if c == b'<' as u16 {
        let (mode, len, class) = if cx.starts(i, "<!--") {
            (Mode::MarkupComment, 4, Class::Comment)
        } else if cx.starts(i, "<![CDATA[") {
            (Mode::CData, 9, Class::Preprocessor)
        } else if cx.is(i + 1, b'?') {
            (Mode::Instruction, 2, Class::Preprocessor)
        } else if cx.is(i + 1, b'!') {
            (Mode::Declaration, 2, Class::Preprocessor)
        } else {
            let closing = cx.is(i + 1, b'/');
            let from = i + 1 + closing as usize;
            if !name_part(cx.at(from)) {
                return (1, Class::Plain);
            }
            if html && !closing {
                let is = |tag: &str| cx.starts_ci(from, tag) && !name_part(cx.at(from + tag.len()));
                st.opening = match () {
                    _ if is("script") => Embed::Script,
                    _ if is("style") => Embed::Style,
                    _ => Embed::None,
                };
            }
            let t = name(cx, st, from, i, Class::Tag);
            if st.mode == Mode::Normal {
                st.mode = Mode::Tag;
            }
            return t;
        };
        st.mode = mode;
        return (len, class);
    }
    if c == b'&' as u16 {
        let end = cx.run_of(i + 1, 32, |u| is_word(u) || u == b'#' as u16);
        if cx.is(end, b';') {
            return (end + 1 - i, Class::Escape);
        }
    }
    let mut j = i + cx.width(i);
    while j < cx.n && !matches!(cx.buf[j], 0x3C | 0x26 | 13) {
        j += cx.width(j);
    }
    (j - i, Class::Plain)
}
