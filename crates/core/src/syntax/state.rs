//! What a row hands to the next one.
use super::Class;

/// Nothing but blanks so far on this line.
pub(super) const LINE_START: u8 = 1;
/// The previous character was a blank, or there is none.
pub(super) const SPACE: u8 = 2;
/// The previous token can end an expression, so `/` divides.
pub(super) const VALUE: u8 = 4;
/// The line ends with a continuation character.
pub(super) const CONTINUED: u8 = 8;
/// After `#include`.
pub(super) const INCLUDE: u8 = 16;
/// Where a YAML key may start.
pub(super) const KEY_POS: u8 = 32;

/// How a quoted text behaves. The bits of [`Str::flags`].
pub(super) const BACKSLASH: u16 = 1;
/// PowerShell's escape character.
pub(super) const BACKTICK: u16 = 2;
/// A doubled closing quote stands for itself.
pub(super) const DOUBLED: u16 = 4;
pub(super) const MULTILINE: u16 = 8;
/// `{expr}`, with `{{` for a brace.
pub(super) const BRACE: u16 = 16;
/// `${expr}`.
pub(super) const DOLLAR_BRACE: u16 = 32;
/// `$(expr)`.
pub(super) const DOLLAR_PAREN: u16 = 64;
/// `$name`.
pub(super) const VARS: u16 = 128;
/// Ends only with the quote and `@` at the start of a line.
pub(super) const HERE: u16 = 256;
/// An attribute value: the tag continues after it.
pub(super) const IN_TAG: u16 = 512;
/// A backslash keeps the next character from closing, but is not an escape.
pub(super) const RAW_BACKSLASH: u16 = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct Str {
    pub close: u8,
    /// How many closing quotes in a row end it.
    pub count: u8,
    pub flags: u16,
    pub class: Class,
}

impl Str {
    pub const fn new(close: u8, flags: u16) -> Str {
        Str { close, count: 1, flags, class: Class::String }
    }
    pub const fn triple(close: u8, flags: u16) -> Str {
        Str { close, count: 3, flags, class: Class::String }
    }
    pub const fn name(close: u8, flags: u16) -> Str {
        Str { close, count: 1, flags, class: Class::Identifier }
    }
    pub fn has(self, f: u16) -> bool {
        self.flags & f != 0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Mode {
    #[default]
    Normal,
    /// The rest of a long word, all one colour.
    Word(Class),
    Number {
        hex: bool,
        exponent: bool,
    },
    /// The rest of the line.
    Line(Class),
    /// A block comment, `depth` levels deep.
    Comment {
        doc: bool,
        depth: u8,
    },
    Str(Str),
    /// PL/SQL `q'[...]'`: ends at this unit followed by `'`.
    QQuote(u16),
    /// Rust `r##"..."##`.
    RawHash(u8),
    /// C++ `R"tag(...)tag"`; the tag is in `State::tag`.
    RawTag,
    Regex {
        in_class: bool,
    },
    HereDoc {
        strip_tabs: bool,
    },
    /// Markdown fenced code.
    Fence {
        tilde: bool,
        len: u8,
    },
    /// YAML `|` or `>` block: lines indented more than this.
    Block(u16),
    /// Inside a markup tag, between its name and `>`.
    Tag,
    MarkupComment,
    CData,
    /// `<?...?>`
    Instruction,
    /// `<!...>`
    Declaration,
}

/// An interpolation that was entered from a string.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) struct Frame {
    pub string: Str,
    /// `(` instead of `{`.
    pub paren: bool,
    /// Brackets opened inside and not yet closed.
    pub depth: u8,
}

/// Interpolations nested deeper than this stay part of their string.
pub(super) const FRAMES: usize = 6;

/// What HTML switches to after the tag it is in.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Embed {
    #[default]
    None,
    Script,
    Style,
}

/// Something that starts at the next line.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(super) enum Pending {
    #[default]
    None,
    HereDoc {
        strip_tabs: bool,
    },
    Block(u16),
}

/// The state between two rows. Small, `Copy` and comparable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct State {
    pub(super) mode: Mode,
    pub(super) flags: u8,
    /// Units of the next row that belong to a token already recognised.
    pub(super) skip: u16,
    pub(super) skip_class: Class,
    /// Unused entries are always default, so that states compare equal.
    pub(super) frames: [Frame; FRAMES],
    pub(super) depth: u8,
    /// Open braces in CSS.
    pub(super) braces: u8,
    /// Leading blanks of a YAML line.
    pub(super) indent: u16,
    pub(super) pending: Pending,
    /// Hash and length of a here-document or raw string delimiter.
    pub(super) tag: u32,
    pub(super) tag_len: u8,
    /// Inside `<script>` or `<style>`.
    pub(super) embed: Embed,
    /// The open tag being read will start one.
    pub(super) opening: Embed,
}

impl Default for State {
    fn default() -> State {
        State {
            mode: Mode::Normal,
            flags: LINE_START | SPACE | KEY_POS,
            skip: 0,
            skip_class: Class::Plain,
            frames: [Frame::default(); FRAMES],
            depth: 0,
            braces: 0,
            indent: 0,
            pending: Pending::None,
            tag: 0,
            tag_len: 0,
            embed: Embed::None,
            opening: Embed::None,
        }
    }
}

impl State {
    pub(super) fn has(&self, f: u8) -> bool {
        self.flags & f != 0
    }
    pub(super) fn set(&mut self, f: u8, on: bool) {
        self.flags = if on { self.flags | f } else { self.flags & !f };
    }
    /// Enters an interpolation. False when they are nested too deeply.
    pub(super) fn push(&mut self, string: Str, paren: bool) -> bool {
        let n = self.depth as usize;
        if n == FRAMES {
            return false;
        }
        self.frames[n] = Frame { string, paren, depth: 0 };
        self.depth += 1;
        self.mode = Mode::Normal;
        self.set(VALUE, false);
        true
    }
    pub(super) fn pop(&mut self) {
        self.depth -= 1;
        let f = std::mem::take(&mut self.frames[self.depth as usize]);
        self.mode = Mode::Str(f.string);
    }
    pub(super) fn drop_frames(&mut self, keep: usize) {
        self.frames[keep..].fill(Frame::default());
        self.depth = keep as u8;
    }

    pub(super) fn end_line(&mut self) {
        let continued = self.has(CONTINUED);
        match self.mode {
            Mode::Word(_) | Mode::Number { .. } | Mode::Regex { .. } => self.mode = Mode::Normal,
            Mode::Line(_) if !continued => self.mode = Mode::Normal,
            Mode::Str(s) if !continued && !s.has(MULTILINE) => self.mode = Mode::Normal,
            _ => {}
        }
        // A string that cannot span lines takes its interpolations with it.
        if !continued {
            if let Some(k) = self.frames[..self.depth as usize].iter().position(|f| !f.string.has(MULTILINE)) {
                self.drop_frames(k);
                self.mode = Mode::Normal;
            }
        }
        match std::mem::take(&mut self.pending) {
            Pending::HereDoc { strip_tabs } => self.mode = Mode::HereDoc { strip_tabs },
            Pending::Block(n) => self.mode = Mode::Block(n),
            Pending::None => {}
        }
        // A continued line is not the start of a new one.
        self.flags = (self.flags & VALUE) | SPACE | if continued { 0 } else { LINE_START | KEY_POS };
        self.indent = 0;
        self.skip = 0;
        self.skip_class = Class::Plain;
    }
}
