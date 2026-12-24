//! Line-based syntax colouring, bracket matching and per-language comment data.
//!
//! The scanner is a state machine over one row of UTF-16 text. A very long line is
//! shown as several rows, so a row may start and end in the middle of a token. Every
//! decision looks at no more than [`LOOKAHEAD`] units ahead and keeps everything it
//! needs from behind in [`State`]; that makes the result independent of where the
//! rows are cut, as long as [`lex`] is given the text that follows on the same line.
//!
//! Limits that follow from the bounded lookahead (see [`LOOKAHEAD`]): constructs that
//! need their end to be recognised (a JSON or YAML key, a CSS property, a Markdown
//! link or emphasis, a quoted string in a log) are shown as ordinary text when they
//! are longer than that, and a word longer than 64 units is never a keyword.
mod bracket;
mod cache;
mod code;
mod detect;
mod lang;
mod lines;
mod markup;
mod prose;
mod scan;
mod state;
mod walk;
mod words;

pub use bracket::{matching, Bracket};
pub use cache::{Cache, Start, MAX_MARKS};
pub use detect::detect;
pub use lang::{Lang, Syntax};
pub use state::State;

/// How much of the rest of a line [`lex`] needs after the row it colours.
pub const LOOKAHEAD: usize = 256;

/// What a piece of text is, as far as colouring goes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Class {
    #[default]
    Plain,
    Comment,
    DocComment,
    String,
    Escape,
    Number,
    Keyword,
    Type,
    Builtin,
    Operator,
    /// Directives, `GO`, the SQL*Plus `/`, XML declarations.
    Preprocessor,
    /// Variables, bind and substitution variables, anchors, lifetimes.
    Variable,
    /// Quoted identifiers such as `"a b"` and `[a b]`.
    Identifier,
    /// Markup tags, labels, section names, CSS selectors.
    Tag,
    /// Markup attributes, decorators and annotations.
    Attribute,
    Key,
    Heading,
    Emphasis,
    Link,
    Warning,
    Error,
}

impl Class {
    /// Brackets in these do not count.
    pub fn is_text(self) -> bool {
        matches!(self, Class::Comment | Class::DocComment | Class::String | Class::Escape | Class::Identifier)
    }
}

/// `[start, end)` in UTF-16 units of the row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Span {
    pub start: u32,
    pub end: u32,
    pub class: Class,
}

/// Colours one row and returns the state the next row starts in.
///
/// * `state` is what the previous row returned, or `State::default()` at the start.
/// * `text` is the row without its line break.
/// * `rest` is what follows on the same line: at least [`LOOKAHEAD`] units, or all of
///   it if there is less. It is ignored when `ends_line` is true.
/// * `ends_line` says that a line break follows `text`. A row that stops just before
///   the break may pass `false` and be followed by an empty row that passes `true`.
///
/// `spans`, if given, is cleared and filled with spans that are in order, do not
/// overlap, cover `text` and never split a surrogate pair.
pub fn lex(lang: Lang, state: State, text: &[u16], rest: &[u16], ends_line: bool, spans: Option<&mut Vec<Span>>) -> State {
    scan::run(lang, state, text, if ends_line { &[] } else { &rest[..rest.len().min(LOOKAHEAD)] }, ends_line, spans)
}
