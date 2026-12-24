//! Differences within one pair of lines, by words.
use super::text::{chars, normalize};
use super::{myers, Options, Tag};
use crate::encoding::Enc;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::atomic::AtomicBool;

/// Longer lines and lines of more words are marked as a whole.
const BYTES: usize = 64 * 1024;
const TOKENS: usize = 4000;

/// A run of one line and the run of the other that stands for it, as byte ranges.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Piece {
    pub tag: Tag,
    pub old: Range<usize>,
    pub new: Range<usize>,
}

#[derive(Clone, Copy, PartialEq)]
enum Class {
    Word,
    Space,
    /// Always its own token: a CJK character or a symbol.
    Alone,
}

fn class(c: char) -> Class {
    let cjk = matches!(c, '\u{2E80}'..='\u{9FFF}' | '\u{AC00}'..='\u{D7AF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}');
    if c.is_whitespace() {
        Class::Space
    } else if !cjk && (c.is_alphanumeric() || c == '_') {
        Class::Word
    } else {
        Class::Alone
    }
}

/// Marks and modifiers that belong to the character before them. Covers the common
/// scripts and emoji, not the whole Unicode grapheme rules.
fn extends(c: char) -> bool {
    matches!(c,
        '\u{0300}'..='\u{036F}' | '\u{0591}'..='\u{05C7}' | '\u{0610}'..='\u{061A}' | '\u{064B}'..='\u{065F}'
        | '\u{0900}'..='\u{0903}' | '\u{093A}'..='\u{094F}' | '\u{0E31}' | '\u{0E34}'..='\u{0E3A}'
        | '\u{0E47}'..='\u{0E4E}' | '\u{1160}'..='\u{11FF}' | '\u{1AB0}'..='\u{1AFF}' | '\u{1DC0}'..='\u{1DFF}'
        | '\u{200C}'..='\u{200D}' | '\u{20D0}'..='\u{20FF}' | '\u{302A}'..='\u{302F}' | '\u{3099}'..='\u{309A}'
        | '\u{FE00}'..='\u{FE0F}' | '\u{FE20}'..='\u{FE2F}' | '\u{1F3FB}'..='\u{1F3FF}'
        | '\u{E0020}'..='\u{E007F}' | '\u{E0100}'..='\u{E01EF}')
}

struct Token {
    key: Vec<u8>,
    at: Range<usize>,
}

fn tokens(line: &[u8], enc: Enc, opts: &Options) -> Option<Vec<Token>> {
    if line.len() > BYTES {
        return None;
    }
    let mut out: Vec<Token> = vec![];
    // What the next character may join, and ignored text before the first token.
    let (mut open, mut joined, mut flags) = (None, false, 0);
    let mut lead = None;
    chars(enc, line, |c, at| {
        let ch = c.unwrap_or('\u{FFFD}');
        let skip = opts.ignore_space && ch.is_whitespace() || opts.ignore_eol && matches!(ch, '\r' | '\n');
        if skip {
            match out.last_mut() {
                Some(t) => t.at.end = at.end,
                None => lead = Some(0),
            }
            open = None;
            return;
        }
        let kind = if c.is_ok() { class(ch) } else { Class::Alone };
        // A flag is two regional indicators.
        let flag = matches!(ch, '\u{1F1E6}'..='\u{1F1FF}');
        let join = out.last().is_some_and(|t| {
            // One byte sequence may stand for two characters.
            at.start < t.at.end
                || extends(ch)
                || joined
                || flag && flags % 2 == 1
                || open == Some(kind) && kind != Class::Alone
        });
        flags = if flag { flags + 1 } else { 0 };
        joined = ch == '\u{200D}';
        if !join {
            let start = lead.take().unwrap_or(at.start);
            out.push(Token { key: vec![], at: start..at.end });
            open = Some(kind);
        }
        if let Some(t) = out.last_mut() {
            t.at.end = at.end;
            normalize(c, enc, opts, &mut t.key);
        }
    });
    if out.is_empty() && !line.is_empty() {
        out.push(Token { key: vec![], at: 0..line.len() });
    }
    (out.len() <= TOKENS).then_some(out)
}

/// Differences between two lines by words: runs of letters and digits, single CJK
/// characters and symbols. `None` when they differ too much to be worth showing, so
/// the whole lines should be marked.
pub fn words(old: &[u8], old_enc: Enc, new: &[u8], new_enc: Enc, opts: &Options) -> Option<Vec<Piece>> {
    let (a, b) = (tokens(old, old_enc, opts)?, tokens(new, new_enc, opts)?);
    let mut symbols: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut keys = |t: &[Token]| -> Vec<u32> {
        let mut key = |t: &Token| {
            let next = symbols.len() as u32;
            *symbols.entry(t.key.clone()).or_insert(next)
        };
        t.iter().map(&mut key).collect()
    };
    let (ka, kb) = (keys(&a), keys(&b));
    let found = myers::changed(&ka, &kb, opts.limits.work, &AtomicBool::new(false))?;
    if found.coarse {
        return None;
    }
    let text = |k: &[u8]| !k.iter().all(u8::is_ascii_whitespace);
    let size = |t: &[Token], changed: &[bool], all: bool| -> usize {
        t.iter().zip(changed).filter(|(t, &c)| (all || c) && text(&t.key)).map(|(t, _)| t.key.len()).sum()
    };
    let total = size(&a, &found.a, true) + size(&b, &found.b, true);
    if (size(&a, &found.a, false) + size(&b, &found.b, false)) * 3 > total * 2 {
        return None;
    }

    let mut out: Vec<Piece> = vec![];
    let (mut i, mut j) = (0, 0);
    let start = |t: &[Token], i: usize, len: usize| t.get(i).map_or(len, |t| t.at.start);
    while i < a.len() || j < b.len() {
        let (from_a, from_b) = (start(&a, i, old.len()), start(&b, j, new.len()));
        let same = i < a.len() && j < b.len() && !found.a[i] && !found.b[j];
        if same {
            (i, j) = (i + 1, j + 1);
        } else {
            while i < a.len() && found.a[i] {
                i += 1;
            }
            while j < b.len() && found.b[j] {
                j += 1;
            }
        }
        let (x, y) = (from_a..start(&a, i, old.len()), from_b..start(&b, j, new.len()));
        let tag = match () {
            _ if same => Tag::Same,
            _ if x.is_empty() => Tag::Insert,
            _ if y.is_empty() => Tag::Delete,
            _ => Tag::Change,
        };
        match out.last_mut() {
            Some(p) if p.tag == tag => (p.old.end, p.new.end) = (x.end, y.end),
            _ => out.push(Piece { tag, old: x, new: y }),
        }
    }
    Some(out)
}
