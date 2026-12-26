//! Keyboard shortcuts as values: how they are written and read, the defaults, and which
//! command held keys stand for. A key is its Windows virtual key code, a plain number,
//! so none of this needs Windows.
use std::fmt;
use std::str::FromStr;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Mods {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

/// Keys with their modifiers, such as `Ctrl+Shift+S`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Chord {
    pub mods: Mods,
    pub key: u16,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct BadChord;

/// Keys that are not a letter, a digit or F1 to F24. `Num` marks the numeric pad, whose
/// keys are not the same as the digits and signs elsewhere.
const NAMED: [(&str, u16); 30] = [
    ("Backspace", 0x08), ("Tab", 0x09), ("Enter", 0x0D), ("Esc", 0x1B), ("Space", 0x20),
    ("PageUp", 0x21), ("PageDown", 0x22), ("End", 0x23), ("Home", 0x24),
    ("Left", 0x25), ("Up", 0x26), ("Right", 0x27), ("Down", 0x28), ("Insert", 0x2D), ("Delete", 0x2E),
    ("Num0", 0x60), ("Num1", 0x61), ("Num2", 0x62), ("Num3", 0x63), ("Num4", 0x64),
    ("Num5", 0x65), ("Num6", 0x66), ("Num7", 0x67), ("Num8", 0x68), ("Num9", 0x69),
    ("NumPlus", 0x6B), ("NumMinus", 0x6D), ("NumSlash", 0x6F), ("Plus", 0xBB), ("Minus", 0xBD),
];
const F1: u16 = 0x70;

fn key_named(s: &str) -> Option<u16> {
    if let [c @ (b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9')] = s.as_bytes() {
        return Some(c.to_ascii_uppercase() as u16);
    }
    if let Some(n) = s.strip_prefix(['F', 'f']).filter(|n| n.starts_with(|c: char| ('1'..='9').contains(&c))) {
        return n.parse::<u16>().ok().filter(|n| *n <= 24).map(|n| F1 + n - 1);
    }
    NAMED.iter().find(|k| k.0.eq_ignore_ascii_case(s)).map(|k| k.1)
}

impl FromStr for Chord {
    type Err = BadChord;
    /// Modifiers in any order, then one key, joined with `+`.
    fn from_str(s: &str) -> Result<Chord, BadChord> {
        let (before, name) = match s.rsplit_once('+') {
            Some((before, name)) => (Some(before), name),
            None => (None, s),
        };
        let mut mods = Mods::default();
        for m in before.iter().flat_map(|b| b.split('+')) {
            let held = match m {
                m if m.eq_ignore_ascii_case("Ctrl") => &mut mods.ctrl,
                m if m.eq_ignore_ascii_case("Alt") => &mut mods.alt,
                m if m.eq_ignore_ascii_case("Shift") => &mut mods.shift,
                _ => return Err(BadChord),
            };
            if std::mem::replace(held, true) {
                return Err(BadChord);
            }
        }
        Ok(Chord { mods, key: key_named(name).ok_or(BadChord)? })
    }
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        for (held, name) in [(self.mods.ctrl, "Ctrl+"), (self.mods.alt, "Alt+"), (self.mods.shift, "Shift+")] {
            if held {
                f.write_str(name)?;
            }
        }
        match self.key {
            k @ (0x30..=0x39 | 0x41..=0x5A) => write!(f, "{}", k as u8 as char),
            k if (F1..F1 + 24).contains(&k) => write!(f, "F{}", k - F1 + 1),
            k => match NAMED.iter().find(|n| n.1 == k) {
                Some(n) => f.write_str(n.0),
                // Has no name, so it cannot be read back either.
                None => write!(f, "{k:#04X}"),
            },
        }
    }
}

/// A default shortcut of a command, known by its stable name.
pub struct Binding {
    pub command: &'static str,
    pub keys: &'static str,
    /// Modifiers that may be held as well without changing what the keys mean.
    pub also: Mods,
}

impl Binding {
    pub fn takes(&self, held: Chord) -> bool {
        let Ok(want) = self.keys.parse::<Chord>() else { return false };
        let fits = |want: bool, also: bool, held: bool| if want { held } else { also || !held };
        want.key == held.key
            && fits(want.mods.ctrl, self.also.ctrl, held.mods.ctrl)
            && fits(want.mods.alt, self.also.alt, held.mods.alt)
            && fits(want.mods.shift, self.also.shift, held.mods.shift)
    }
}

const fn also(ctrl: bool, alt: bool, shift: bool) -> Mods {
    Mods { ctrl, alt, shift }
}
const NONE: Mods = also(false, false, false);
const SHIFT: Mods = also(false, false, true);
const ALT: Mods = also(false, true, false);
const ALT_SHIFT: Mods = also(false, true, true);
const CTRL_ALT: Mods = also(true, true, false);
const ANY: Mods = also(true, true, true);

const fn bind(command: &'static str, keys: &'static str, also: Mods) -> Binding {
    Binding { command, keys, also }
}

/// A command may have several bindings; its menu shows the first. Names are those of
/// docs/功能對照.md. Ctrl+Alt is how AltGr arrives and types characters, so no binding
/// on a character key allows it as an extra. Cursor movement and scrolling are not
/// here: they are part of editing, not commands.
pub const DEFAULTS: &[Binding] = &[
    bind("file.new", "Ctrl+N", SHIFT),
    bind("file.open", "Ctrl+O", SHIFT),
    bind("file.reload", "Ctrl+R", NONE),
    bind("file.reload", "F5", ANY),
    bind("file.save", "Ctrl+S", NONE),
    bind("file.save_all", "Ctrl+Shift+S", NONE),
    bind("file.open_window", "Alt+F6", NONE),
    bind("file.save_as", "Ctrl+Alt+S", SHIFT),
    bind("file.close", "Ctrl+W", NONE),
    bind("file.close_all", "Ctrl+Shift+W", NONE),
    bind("file.reopen", "Ctrl+Shift+T", NONE),
    bind("tab.next", "Ctrl+PageDown", NONE),
    bind("tab.prev", "Ctrl+PageUp", NONE),
    bind("tab.move_next", "Ctrl+Shift+PageDown", NONE),
    bind("tab.move_prev", "Ctrl+Shift+PageUp", NONE),
    bind("tab.switch_next", "Ctrl+Tab", NONE),
    bind("tab.switch_prev", "Ctrl+Shift+Tab", NONE),
    bind("tab.1", "Ctrl+Num1", NONE),
    bind("tab.2", "Ctrl+Num2", NONE),
    bind("tab.3", "Ctrl+Num3", NONE),
    bind("tab.4", "Ctrl+Num4", NONE),
    bind("tab.5", "Ctrl+Num5", NONE),
    bind("tab.6", "Ctrl+Num6", NONE),
    bind("tab.7", "Ctrl+Num7", NONE),
    bind("tab.8", "Ctrl+Num8", NONE),
    bind("tab.9", "Ctrl+Num9", NONE),
    bind("edit.undo", "Ctrl+Z", NONE),
    bind("edit.undo", "Alt+Backspace", NONE),
    bind("edit.redo", "Ctrl+Y", SHIFT),
    bind("edit.redo", "Ctrl+Shift+Z", NONE),
    bind("edit.cut", "Ctrl+X", SHIFT),
    bind("edit.cut", "Shift+Delete", ALT),
    bind("edit.copy", "Ctrl+C", SHIFT),
    bind("edit.copy", "Ctrl+Insert", ALT_SHIFT),
    bind("edit.paste", "Ctrl+V", SHIFT),
    bind("edit.paste", "Shift+Insert", ALT),
    bind("edit.select_all", "Ctrl+A", SHIFT),
    bind("edit.delete", "Delete", ALT),
    bind("search.find", "Ctrl+F", SHIFT),
    bind("search.next", "F3", CTRL_ALT),
    bind("search.prev", "Shift+F3", CTRL_ALT),
    bind("go.line", "Ctrl+G", SHIFT),
    bind("view.zoom_in", "Ctrl+Plus", SHIFT),
    bind("view.zoom_in", "Ctrl+NumPlus", SHIFT),
    bind("view.zoom_out", "Ctrl+Minus", SHIFT),
    bind("view.zoom_out", "Ctrl+NumMinus", SHIFT),
];

/// The command the held keys stand for.
pub fn command(held: Chord) -> Option<&'static str> {
    DEFAULTS.iter().find(|b| b.takes(held)).map(|b| b.command)
}
/// The shortcut a command is shown with.
pub fn shown(command: &str) -> Option<&'static str> {
    DEFAULTS.iter().find(|b| b.command == command).map(|b| b.keys)
}
