//! The scanner for programming and data languages.
use super::lang::*;
use super::scan::*;
use super::state::*;
use super::{Class, LOOKAHEAD};

/// Longest word that is looked up.
const WORD: usize = 64;

pub(super) fn step(cx: &mut Cx, lang: Lang, st: &mut State, i: usize) -> Token {
    let def = lang.def();
    match st.mode {
        Mode::Normal => normal(cx, def, lang, st, i),
        Mode::Str(s) => string(cx, st, s, i),
        Mode::Comment { .. } => comment(cx, st, i, def.block.unwrap_or(("/*", "*/")), def.nested),
        Mode::Line(class) => line(cx, st, class, i, def.has(CPP)),
        Mode::Word(class) => word_rest(cx, st, class, i, |c| part(def, c)),
        Mode::Number { .. } => {
            let extra = if def.has(CPP) { "'" } else if def.has(CSS) { "%" } else { "" };
            number(cx, st, i, extra)
        }
        Mode::QQuote(close) => {
            let mut j = i;
            while j < cx.n && cx.buf[j] != 13 {
                if cx.buf[j] == close && cx.is(j + 1, b'\'') {
                    st.mode = Mode::Normal;
                    return (j + 2 - i, Class::String);
                }
                j += cx.width(j);
            }
            (j - i, Class::String)
        }
        Mode::RawHash(hashes) => {
            let mut j = i;
            while j < cx.n && cx.buf[j] != 13 {
                if cx.is(j, b'"') && (1..=hashes as usize).all(|k| cx.is(j + k, b'#')) {
                    st.mode = Mode::Normal;
                    return (j + 1 + hashes as usize - i, Class::String);
                }
                j += cx.width(j);
            }
            (j - i, Class::String)
        }
        Mode::RawTag => {
            let len = st.tag_len as usize;
            let mut j = i;
            while j < cx.n && cx.buf[j] != 13 {
                if cx.is(j, b')')
                    && cx.is(j + 1 + len, b'"')
                    && cx.buf.get(j + 1..j + 1 + len).is_some_and(|t| hash(t) == st.tag)
                {
                    st.mode = Mode::Normal;
                    (st.tag, st.tag_len) = (0, 0);
                    return (j + 2 + len - i, Class::String);
                }
                j += cx.width(j);
            }
            (j - i, Class::String)
        }
        Mode::Regex { in_class } => regex(cx, st, i, in_class),
        Mode::HereDoc { strip_tabs } => here_doc(cx, st, i, strip_tabs),
        // Modes of other scanners, left over only if the caller changed language.
        _ => {
            st.mode = Mode::Normal;
            (0, Class::Plain)
        }
    }
}

fn part(def: &Def, c: u16) -> bool {
    is_word(c) || is_one_of(c, def.word_part)
}

fn starts_word(def: &Def, c: u16) -> bool {
    is_word(c) && !is_digit(c) || is_one_of(c, def.word_start)
}

fn normal(cx: &mut Cx, def: &'static Def, lang: Lang, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    if is_blank(c) {
        return blank(cx, st, i);
    }
    if st.has(LINE_START) {
        if let Some(t) = line_start(cx, def, st, i) {
            return t;
        }
    }
    if let Some(t) = comment_start(cx, def, st, i) {
        return t;
    }
    if let Some(t) = special(cx, def, st, i) {
        return t;
    }
    for &(opener, mut s) in def.strings {
        if opener.as_bytes()[0] as u16 == c && cx.starts(i, opener) {
            if def.has(JSON) && c == b'"' as u16 && is_key(cx, i) {
                s.class = Class::Key;
            }
            return open(cx, st, s, i, opener.len());
        }
    }
    if is_digit(c) || c == b'.' as u16 && is_digit(cx.at(i + 1)) && !st.has(VALUE) {
        return number_start(cx, st, i);
    }
    if starts_word(def, c) {
        return word(cx, def, lang, st, i);
    }
    punctuation(cx, def, st, i)
}

/// Whether the string at `i` is followed by a colon.
fn is_key(cx: &Cx, i: usize) -> bool {
    let limit = i + LOOKAHEAD;
    let mut j = i + 1;
    while j < limit && j < cx.buf.len() {
        match cx.buf[j] {
            0x5C => j += 2,
            0x22 => return cx.is(cx.blanks(j + 1, limit), b':'),
            _ => j += 1,
        }
    }
    false
}

/// Rules that only apply to the first thing on a line.
fn line_start(cx: &mut Cx, def: &Def, st: &mut State, i: usize) -> Option<Token> {
    let c = cx.buf[i];
    if def.has(PREPROCESSOR) && c == b'#' as u16 {
        let from = cx.blanks(i + 1, cx.buf.len().min(i + WORD));
        let end = cx.run_of(from, WORD, is_word);
        token(st, false);
        st.set(INCLUDE, cx.starts(from, "include"));
        return Some((end - i, Class::Preprocessor));
    }
    if def.has(PLSQL) {
        if c == b'/' as u16 && cx.eol(cx.blanks(i + 1, cx.buf.len().min(i + WORD))) {
            token(st, false);
            return Some((1, Class::Preprocessor));
        }
        // SQL*Plus commands that take the rest of the line as it is.
        for command in ["rem", "remark", "prompt"] {
            let end = i + command.len();
            if cx.starts_ci(i, command) && (cx.eol(end) || is_blank(cx.at(end))) {
                return Some(begin_line(cx, st, Class::Comment, i));
            }
        }
    }
    if def.has(TSQL) && cx.starts_ci(i, "go") && !part(def, cx.at(i + 2)) {
        // `GO`, `GO 10` and nothing else but a comment.
        let limit = cx.buf.len().min(i + WORD);
        let count = cx.blanks(i + 2, limit);
        let end = cx.blanks(cx.run_of(count, 10, is_digit), limit);
        if cx.eol(end) || cx.starts(end, "--") {
            token(st, false);
            return Some((2, Class::Preprocessor));
        }
    }
    None
}

fn comment_start(cx: &mut Cx, def: &Def, st: &mut State, i: usize) -> Option<Token> {
    let c = cx.buf[i];
    let leads = |lit: &str| lit.as_bytes()[0] as u16 == c;
    if let Some(&(open, close)) = def.block.as_ref() {
        if leads(open) && cx.starts(i, open) {
            let doc = def.doc_block.iter().any(|d| cx.starts(i, d))
                && !cx.starts(i + 2, close)
                && !cx.is(i + 3, b'*');
            st.mode = Mode::Comment { doc, depth: 1 };
            st.set(SPACE, false);
            return Some((open.len(), if doc { Class::DocComment } else { Class::Comment }));
        }
    }
    // In a shell `#` starts a comment only as its own word.
    if def.has(SHELL | POWERSHELL) && !st.has(SPACE | LINE_START) {
        return None;
    }
    for &open in def.line {
        if leads(open) && cx.starts(i, open) {
            // `////` is a plain comment again.
            let doc = def.doc_line.iter().any(|d| cx.starts(i, d)) && !cx.is(i + 3, b'/');
            let class = if doc { Class::DocComment } else { Class::Comment };
            st.mode = Mode::Line(class);
            return Some((open.len(), class));
        }
    }
    None
}

/// Constructs that a table cannot describe.
fn special(cx: &mut Cx, def: &'static Def, st: &mut State, i: usize) -> Option<Token> {
    let c = cx.buf[i];
    let next = cx.at(i + 1);
    let name = |cx: &Cx, from: usize| cx.run_of(from, WORD, |u| part(def, u)) - i;
    let prefixed = |cx: &Cx, st: &mut State, from: usize, class: Class| {
        let len = name(cx, from);
        token(st, true);
        (len, class)
    };
    if def.has(PLSQL | BIND) && c == b':' as u16 {
        if next == b':' as u16 {
            token(st, false);
            return Some((2, Class::Operator));
        }
        if is_word(next) {
            return Some(prefixed(cx, st, i + 1, Class::Variable));
        }
    }
    if def.has(PLSQL) && c == b'&' as u16 {
        let from = i + 1 + (next == b'&' as u16) as usize;
        if is_word(cx.at(from)) {
            return Some(prefixed(cx, st, from, Class::Variable));
        }
    }
    if def.has(TSQL) && c == b'@' as u16 {
        let from = i + 1 + (next == b'@' as u16) as usize;
        return Some(prefixed(cx, st, from, Class::Variable));
    }
    if def.has(AT_NAME) && c == b'@' as u16 && is_word(next) {
        return Some(prefixed(cx, st, i + 1, Class::Attribute));
    }
    if def.has(SHELL | POWERSHELL) && c == b'$' as u16 {
        if let Some(len) = variable(cx, i) {
            token(st, true);
            return Some((len, Class::Variable));
        }
    }
    if def.has(SHELL) {
        if c == b'\\' as u16 {
            return Some(escape(cx, st, i));
        }
        if c == b'<' as u16 && next == b'<' as u16 {
            return Some(here_doc_start(cx, st, i));
        }
    }
    if def.has(POWERSHELL) {
        if c == b'`' as u16 {
            return Some(escape(cx, st, i));
        }
        if c == b'@' as u16 && (next == b'"' as u16 || next == b'\'' as u16) && cx.eol(cx.blanks(i + 2, cx.buf.len().min(i + LOOKAHEAD))) {
            let inner = if next == b'"' as u16 { VARS | DOLLAR_PAREN | BACKTICK } else { 0 };
            return Some(open(cx, st, Str::new(next as u8, HERE | MULTILINE | inner), i, 2));
        }
        // `-eq`, `-match` and parameter names.
        if c == b'-' as u16 && is_letter(next) && st.has(SPACE | LINE_START) {
            return Some(prefixed(cx, st, i + 1, Class::Operator));
        }
    }
    if def.has(RUST) {
        if c == b'\'' as u16 {
            return Some(rust_quote(cx, st, i));
        }
        if c == b'#' as u16 && (next == b'[' as u16 || next == b'!' as u16 && cx.is(i + 2, b'[')) {
            token(st, false);
            let len = if next == b'!' as u16 { 2 } else { 1 };
            return Some((len, Class::Preprocessor));
        }
    }
    if def.has(CSS) {
        return css(cx, st, i);
    }
    if st.has(INCLUDE) && c == b'<' as u16 {
        let end = cx.run_of(i + 1, WORD * 2, |u| u != b'>' as u16 && u != 13);
        if cx.is(end, b'>') {
            token(st, true);
            st.set(INCLUDE, false);
            return Some((end + 1 - i, Class::String));
        }
    }
    if def.has(REGEX) && c == b'/' as u16 && !st.has(VALUE) {
        // `/>` closes a JSX tag, unless it is the regular expression `/>/`.
        if next != b'>' as u16 || cx.is(i + 2, b'/') {
            token(st, true);
            st.mode = Mode::Regex { in_class: false };
            return Some((1, Class::String));
        }
    }
    None
}

/// An escape outside quotes, so that `\'` does not open a string.
fn escape(cx: &Cx, st: &mut State, i: usize) -> Token {
    token(st, true);
    if cx.eol(i + 1) {
        st.set(CONTINUED, true);
        return (1, Class::Escape);
    }
    (1 + cx.width(i + 1), Class::Escape)
}

/// `<<WORD`, `<<-WORD` and `<<'WORD'`. Only the first one of a line is followed.
fn here_doc_start(cx: &Cx, st: &mut State, i: usize) -> Token {
    token(st, false);
    if cx.is(i + 2, b'<') {
        return (3, Class::Operator);
    }
    let strip_tabs = cx.is(i + 2, b'-');
    let limit = cx.buf.len().min(i + WORD);
    let mut from = cx.blanks(i + 2 + strip_tabs as usize, limit);
    let quote = cx.at(from);
    let quoted = quote == b'\'' as u16 || quote == b'"' as u16;
    from += (quoted || quote == b'\\' as u16) as usize;
    let end = cx.run_of(from, WORD, |u| is_word(u) || u == b'-' as u16);
    // A digit would be a shift in `$(( 1 << 2 ))`.
    if end > from && !is_digit(cx.at(from)) && st.pending == Pending::None {
        (st.tag, st.tag_len) = (hash(&cx.buf[from..end]), (end - from) as u8);
        st.pending = Pending::HereDoc { strip_tabs };
        let stop = end + (quoted && cx.at(end) == quote) as usize;
        return (stop - i, Class::String);
    }
    (2, Class::Operator)
}

fn here_doc(cx: &Cx, st: &mut State, i: usize, strip_tabs: bool) -> Token {
    if st.has(LINE_START) {
        if strip_tabs && cx.buf[i] == 9 {
            return (1, Class::String);
        }
        st.set(LINE_START, false);
        let end = i + st.tag_len as usize;
        if cx.eol(end) && cx.buf.get(i..end).is_some_and(|w| hash(w) == st.tag) {
            st.mode = Mode::Normal;
            (st.tag, st.tag_len) = (0, 0);
            return (end - i, Class::String);
        }
    }
    line(cx, st, Class::String, i, false)
}

fn rust_quote(cx: &Cx, st: &mut State, i: usize) -> Token {
    let next = cx.at(i + 1);
    if next == b'\\' as u16 || cx.is(i + 1 + cx.width(i + 1), b'\'') {
        return open(cx, st, Str::new(b'\'', BACKSLASH), i, 1);
    }
    // A lifetime or a label.
    token(st, true);
    (cx.run_of(i + 1, WORD, is_word) - i, Class::Variable)
}

fn regex(cx: &Cx, st: &mut State, i: usize, mut in_class: bool) -> Token {
    let c = cx.buf[i];
    let mut len = cx.width(i);
    if c == b'\\' as u16 && !cx.eol(i + 1) {
        len += cx.width(i + 1);
    } else if c == b'/' as u16 && !in_class {
        // The flags follow.
        st.mode = Mode::Word(Class::String);
        return (1, Class::String);
    } else if c == b'[' as u16 {
        in_class = true;
    } else if c == b']' as u16 {
        in_class = false;
    }
    st.mode = Mode::Regex { in_class };
    (len, if cx.eol(i + len) { Class::Error } else { Class::String })
}

/// Selectors, properties and values. `braces` counts the blocks around.
fn css(cx: &mut Cx, st: &mut State, i: usize) -> Option<Token> {
    let c = cx.buf[i];
    let part = |u: u16| is_word(u) || u == b'-' as u16;
    let next = cx.at(i + 1);
    let prefixed = |cx: &Cx, st: &mut State, class: Class| {
        // Only a property starts a value.
        token(st, st.has(VALUE));
        (cx.run_of(i + 1, WORD, part) - i, class)
    };
    if c == b'@' as u16 {
        return Some(prefixed(cx, st, Class::Preprocessor));
    }
    if c == b'!' as u16 {
        return Some(prefixed(cx, st, Class::Keyword));
    }
    if c == b'#' as u16 && part(next) {
        let class = if st.braces > 0 && st.has(VALUE) { Class::Number } else { Class::Tag };
        return Some(prefixed(cx, st, class));
    }
    if c == b'.' as u16 && part(next) && !is_digit(next) {
        return Some(prefixed(cx, st, Class::Tag));
    }
    if is_digit(c) || (c == b'-' as u16 || c == b'.' as u16) && is_digit(next) {
        let value = st.has(VALUE);
        let t = number_start(cx, st, i);
        st.set(VALUE, value);
        return Some(t);
    }
    if !part(c) {
        return None;
    }
    let end = cx.run_of(i, WORD, part);
    if end - i == WORD && part(cx.at(end)) {
        st.mode = Mode::Word(Class::Plain);
        token(st, false);
        return Some((end - i, Class::Plain));
    }
    let limit = cx.buf.len().min(i + LOOKAHEAD);
    let after = cx.blanks(end, limit);
    let block_end = |u: u16| u == b';' as u16 || u == b'{' as u16 || u == b'}' as u16;
    let class = if st.braces == 0 {
        // `(max-width: 10px)`; a pseudo class has no blank after its colon.
        if after < limit && cx.is(after, b':') && is_blank(cx.at(after + 1)) { Class::Key } else { Class::Tag }
    } else if after < limit && cx.is(after, b'{') {
        Class::Tag
    } else if after < limit && cx.is(after, b':') && !st.has(VALUE) {
        // `a:hover {` inside `@media` is a selector, `color: red;` a property.
        match cx.find(0, after, block_end).filter(|&j| j < limit) {
            Some(j) if cx.is(j, b'{') => Class::Tag,
            _ => Class::Key,
        }
    } else {
        Class::Plain
    };
    // `VALUE` marks what follows a property until the declaration ends.
    let value = st.has(VALUE) || class == Class::Key;
    token(st, value);
    Some((end - i, class))
}

fn word(cx: &mut Cx, def: &'static Def, lang: Lang, st: &mut State, i: usize) -> Token {
    let mut end = i + cx.width(i);
    let limit = cx.buf.len().min(i + WORD);
    while end < limit && part(def, cx.buf[end]) {
        end += cx.width(end);
    }
    if end >= i + WORD && part(def, cx.at(end)) {
        token(st, true);
        st.mode = Mode::Word(Class::Plain);
        return (end - i, Class::Plain);
    }
    if let Some(t) = string_prefix(cx, def, st, i, end) {
        return t;
    }
    let found = lang.word(&cx.buf[i..end]);
    let mut class = found.unwrap_or(Class::Plain);
    if found.is_none() {
        if def.has(RUST) && cx.is(end, b'!') && !cx.is(end + 1, b'=') {
            end += 1;
            class = Class::Builtin;
        } else if def.has(POWERSHELL) && cx.buf[i..end].contains(&(b'-' as u16)) {
            class = Class::Builtin;
        }
    }
    token(st, class != Class::Keyword);
    (end - i, class)
}

/// Words that are the start of a quoted text: `f"`, `rb'`, `r#"`, `u8R"(`, `q'[`.
fn string_prefix(cx: &mut Cx, def: &'static Def, st: &mut State, i: usize, end: usize) -> Option<Token> {
    let next = cx.at(end);
    let quote = next == b'"' as u16 || next == b'\'' as u16;
    if !(quote || next == b'#' as u16 && def.has(RUST)) || end - i > 3 {
        return None;
    }
    let mut word = [0u8; 3];
    for (k, &u) in word.iter_mut().zip(&cx.buf[i..end]) {
        *k = u8::try_from(u).ok()?;
    }
    let word = &word[..end - i];
    if def.has(PLSQL) && next == b'\'' as u16 && (word.eq_ignore_ascii_case(b"q") || word.eq_ignore_ascii_case(b"nq")) {
        let open = cx.at(end + 1);
        if open > 32 && !(0xD800..0xE000).contains(&open) {
            let close = match u8::try_from(open) {
                Ok(b'[') => b']' as u16,
                Ok(b'(') => b')' as u16,
                Ok(b'{') => b'}' as u16,
                Ok(b'<') => b'>' as u16,
                _ => open,
            };
            token(st, true);
            st.mode = Mode::QQuote(close);
            return Some((end + 2 - i, Class::String));
        }
    }
    if def.has(PYTHON) {
        return python_string(cx, st, i, end, word);
    }
    if def.has(RUST) {
        if matches!(word, b"r" | b"br" | b"cr") {
            let hashes = cx.run_of(end, 200, |u| u == b'#' as u16) - end;
            if cx.is(end + hashes, b'"') {
                token(st, true);
                st.mode = Mode::RawHash(hashes as u8);
                return Some((end + hashes + 1 - i, Class::String));
            }
        } else if matches!(word, b"b" | b"c") && quote {
            return Some(open(cx, st, Str::new(next as u8, BACKSLASH | MULTILINE), i, end + 1 - i));
        }
    }
    if def.has(CPP) && next == b'"' as u16 && matches!(word, b"R" | b"u8R" | b"uR" | b"UR" | b"LR") {
        let paren = cx.run_of(end + 1, 17, |u| u != b'(' as u16 && u != b'"' as u16 && u > 32);
        if cx.is(paren, b'(') {
            token(st, true);
            st.mode = Mode::RawTag;
            (st.tag, st.tag_len) = (hash(&cx.buf[end + 1..paren]), (paren - end - 1) as u8);
            return Some((paren + 1 - i, Class::String));
        }
    }
    None
}

fn python_string(cx: &Cx, st: &mut State, i: usize, end: usize, word: &[u8]) -> Option<Token> {
    let lower: Vec<u8> = word.to_ascii_lowercase();
    let known = matches!(&lower[..], b"r" | b"u" | b"f" | b"b" | b"t" | b"rb" | b"br" | b"rf" | b"fr" | b"rt" | b"tr");
    known.then(|| python_quote(cx, st, i, end, &lower))
}

/// The quote at `at`, after the prefix that starts at `i`.
fn python_quote(cx: &Cx, st: &mut State, i: usize, at: usize, prefix: &[u8]) -> Token {
    let q = cx.buf[at] as u8;
    let triple = cx.is(at + 1, q) && cx.is(at + 2, q);
    let mut flags = if prefix.contains(&b'r') { RAW_BACKSLASH } else { BACKSLASH };
    if prefix.iter().any(|c| matches!(c, b'f' | b't')) {
        flags |= BRACE;
    }
    let (s, len) = if triple { (Str::triple(q, flags | MULTILINE), 3) } else { (Str::new(q, flags), 1) };
    open(cx, st, s, i, at + len - i)
}

fn punctuation(cx: &mut Cx, def: &Def, st: &mut State, i: usize) -> Token {
    let c = cx.buf[i];
    if def.has(PYTHON) && (c == b'"' as u16 || c == b'\'' as u16) {
        return python_quote(cx, st, i, i, b"");
    }
    if c >= 0x80 {
        token(st, false);
        return (cx.width(i), Class::Plain);
    }
    if let Some(top) = st.depth.checked_sub(1).map(|n| n as usize) {
        let frame = st.frames[top];
        let (open, close) = if frame.paren { (b'(', b')') } else { (b'{', b'}') };
        if c == open as u16 {
            st.frames[top].depth = frame.depth.saturating_add(1);
        } else if c == close as u16 {
            if frame.depth == 0 {
                st.pop();
                return (1, Class::Operator);
            }
            st.frames[top].depth = frame.depth - 1;
        }
    }
    if c == b'.' as u16 && cx.is(i + 1, b'.') {
        token(st, false);
        return (2, Class::Operator);
    }
    // `i++ / 2` divides.
    if def.has(REGEX) && (c == b'+' as u16 || c == b'-' as u16) && cx.is(i + 1, c as u8) {
        token(st, st.has(VALUE));
        return (2, Class::Operator);
    }
    let mut value = c == b')' as u16 || c == b']' as u16;
    if def.has(CSS) {
        match c as u8 {
            b'{' => st.braces = st.braces.saturating_add(1),
            b'}' => st.braces = st.braces.saturating_sub(1),
            _ => {}
        }
        // Stays set inside a value, until `;` or a brace.
        value = !matches!(c as u8, b';' | b'{' | b'}') && st.has(VALUE);
    }
    // `</` of a JSX tag is not followed by a regular expression.
    if def.has(REGEX) && c == b'<' as u16 && cx.is(i + 1, b'/') && !cx.is(i + 2, b'/') && !cx.is(i + 2, b'*') {
        token(st, false);
        return (2, Class::Operator);
    }
    token(st, value);
    // A comment may follow these directly.
    if def.has(SHELL | POWERSHELL) && is_one_of(c, ";|&({") {
        st.set(SPACE, true);
    }
    (1, Class::Operator)
}
