//! Runs the scanner over a stretch of a document. Memory stays bounded and time
//! linear however long the lines are.
use super::{lex, Lang, Span, State, LOOKAHEAD};
use crate::encoding::{Decoded, Enc};
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};

/// Bytes lexed per read.
const CHUNK: u64 = 64 * 1024;
/// Bytes that are sure to hold `LOOKAHEAD` units in every encoding.
pub(super) const LOOK_BYTES: usize = LOOKAHEAD * 4 + 8;

/// A segment: where it starts, its text and its colours. Returns false to stop.
pub(super) type Visit<'a> = dyn FnMut(u64, &Decoded, &[Span]) -> bool + 'a;

/// The first character start at or after `n` in `b`, which starts on one.
fn boundary(e: Enc, b: &[u8], n: usize) -> usize {
    if e.unit() == 1 {
        return e.step_to(b, 0, n).min(b.len());
    }
    let mut cut = (n + 1) & !1;
    if cut < b.len() && e.snap(b, cut) != cut {
        cut += 2;
    }
    cut.min(b.len())
}

/// Lexes `from..to` starting in `state`. `read` fills a buffer with a range of the
/// document, or returns false if it is not loaded, and then the result is `None`.
/// Otherwise returns where it stopped (`to`, moved on to a character start) and the
/// state there.
#[allow(clippy::too_many_arguments)]
pub(super) fn walk(
    lang: Lang,
    enc: Enc,
    len: u64,
    read: &mut dyn FnMut(u64, u64, &mut Vec<u8>) -> io::Result<bool>,
    from: u64,
    mut state: State,
    to: u64,
    cancel: &AtomicBool,
    mut visit: Option<&mut Visit>,
) -> io::Result<Option<(u64, State)>> {
    let (u, to) = (enc.unit(), to.min(len));
    let (mut pos, mut buf, mut spans) = (from, Vec::new(), Vec::new());
    while pos < to {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let end = (pos + CHUNK).min(to);
        if !read(pos, (end + LOOK_BYTES as u64).min(len), &mut buf)? {
            return Ok(None);
        }
        let limit = (end - pos) as usize;
        let mut at = 0;
        while at < limit && at < buf.len() {
            let b = &buf[at..];
            let newline = enc.after_nth_newline(b, 1);
            let line = newline.map_or(b.len(), |n| n - u);
            let (cut, step, ends) = match newline {
                Some(n) if n <= limit - at => (line, n, true),
                _ => {
                    let cut = if line <= limit - at { line } else { boundary(enc, b, limit - at) };
                    (cut, cut, false)
                }
            };
            let text = enc.decode(&b[..cut]);
            let rest = if ends { vec![] } else { enc.decode(&b[cut..line.min(cut + LOOK_BYTES)]).text };
            let colours = visit.is_some().then_some(&mut spans);
            state = lex(lang, state, &text.text, &rest, ends, colours);
            if let Some(v) = visit.as_deref_mut() {
                if !v(pos + at as u64, &text, &spans) {
                    return Ok(Some((pos + (at + step) as u64, state)));
                }
            }
            // Half a UTF-16 unit at the very end of a damaged file.
            at += step.max(1);
        }
        pos += at.max(1) as u64;
    }
    Ok(Some((pos.min(len), state)))
}
