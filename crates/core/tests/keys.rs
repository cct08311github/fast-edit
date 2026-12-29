use fastedit_core::keys::{command, BadChord, Chord, Mods, DEFAULTS};

fn every_mods() -> impl Iterator<Item = Mods> {
    (0..8).map(|i| Mods { ctrl: i & 1 != 0, alt: i & 2 != 0, shift: i & 4 != 0 })
}

#[test]
fn writing_and_reading_agree() {
    let mut named = 0;
    for key in 0..=255 {
        for mods in every_mods() {
            let chord = Chord { mods, key };
            let text = chord.to_string();
            if !text.contains("0x") {
                assert_eq!(text.parse(), Ok(chord), "{text}");
                named += 1;
            } else {
                assert_eq!(text.parse::<Chord>(), Err(BadChord), "{text}");
            }
        }
    }
    // Letters, digits, F1 to F24 and the named keys, each with every set of modifiers.
    assert_eq!(named, (26 + 10 + 24 + 30) * 8);
    let all: Chord = "shift+ALT+ctrl+s".parse().unwrap();
    assert_eq!(all.to_string(), "Ctrl+Alt+Shift+S");
    for b in DEFAULTS {
        let chord = b.keys.parse::<Chord>().unwrap();
        assert_eq!(chord.to_string(), b.keys);
        assert_eq!(command(chord), Some(b.command));
        // The window filters AltGr before consulting this left-Alt binding.
        if (0x30..=0x5a).contains(&chord.key) && chord.mods.ctrl && chord.mods.alt {
            assert_eq!((b.command, b.keys), ("file.save_as", "Ctrl+Alt+S"));
        }
    }
}

#[test]
fn invalid_text_is_refused() {
    for bad in [
        "", "+", "S+", "Ctrl", "Ctrl+", "+S", "Ctrl++", "Ctrl++S", "Ctrl+Ctrl+S", "Win+S", "S+Ctrl", "Ctrl + S", " S", "Ctrl+SS",
        "Ctrl+中", "Ctrl+-", "F0", "F00", "F01", "F25", "F+1", "Ctrl-S",
    ] {
        assert_eq!(bad.parse::<Chord>(), Err(BadChord), "{bad:?}");
    }
}

#[test]
fn the_numeric_pad_is_not_the_digits() {
    let (pad, digit): (Chord, Chord) = ("Ctrl+Num1".parse().unwrap(), "Ctrl+1".parse().unwrap());
    assert!(pad != digit && pad.mods == digit.mods);
}

#[test]
fn no_two_commands_share_keys() {
    for key in 0..=255 {
        for mods in every_mods() {
            let chord = Chord { mods, key };
            let mut takers: Vec<&str> = DEFAULTS.iter().filter(|b| b.takes(chord)).map(|b| b.command).collect();
            takers.dedup();
            assert!(takers.len() <= 1, "{chord}: {takers:?}");
        }
    }
}

/// What the key handler did before there was a table, for every key and modifier that
/// cursor movement and scrolling do not take.
fn before(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    const INSERT: u16 = 0x2D;
    const DELETE: u16 = 0x2E;
    const F3: u16 = 0x72;
    const F5: u16 = 0x74;
    Some(match (vk, ctrl, alt) {
        (DELETE, false, _) if !shift => "edit.delete",
        (DELETE, false, _) => "edit.cut",
        (INSERT, true, _) => "edit.copy",
        (INSERT, false, _) if shift => "edit.paste",
        (F3, _, _) => if shift { "search.prev" } else { "search.next" },
        (F5, _, _) => "file.reload",
        (0x53, true, true) => "file.save_as",
        (_, true, true) => return None,
        (0x4E, true, _) => "file.new",
        (0x4F, true, _) => "file.open",
        (0x53, true, _) => "file.save",
        (0x5A, true, _) => if shift { "edit.redo" } else { "edit.undo" },
        (0x59, true, _) => "edit.redo",
        (0x58, true, _) => "edit.cut",
        (0x43, true, _) => "edit.copy",
        (0x56, true, _) => "edit.paste",
        (0x41, true, _) => "edit.select_all",
        (0x46, true, _) => "search.find",
        (0x47, true, _) => "go.line",
        (0xBB | 0x6B, true, _) => "view.zoom_in",
        (0xBD | 0x6D, true, _) => "view.zoom_out",
        _ => return None,
    })
}

/// Keys given to tabs, on purpose. Ctrl+PageUp and Ctrl+PageDown, with or without
/// Shift, used to move by a page like the plain keys; the others did nothing.
fn changed(key: u16, ctrl: bool, shift: bool, alt: bool) -> Option<&'static str> {
    const NUM: [&str; 9] = ["tab.1", "tab.2", "tab.3", "tab.4", "tab.5", "tab.6", "tab.7", "tab.8", "tab.9"];
    Some(match (key, ctrl, shift, alt) {
        (0x75, false, false, true) => "file.open_window",
        (0x57, true, false, false) => "file.close",
        (0x57, true, true, false) => "file.close_all",
        (0x54, true, true, false) => "file.reopen",
        (0x09, true, false, false) => "tab.switch_next",
        (0x09, true, true, false) => "tab.switch_prev",
        (0x22, true, false, false) => "tab.next",
        (0x21, true, false, false) => "tab.prev",
        (0x22, true, true, false) => "tab.move_next",
        (0x21, true, true, false) => "tab.move_prev",
        (0x61..=0x69, true, false, false) => NUM[(key - 0x61) as usize],
        _ => return None,
    })
}

#[test]
fn defaults_do_what_the_keys_did_before_but_for_those_listed() {
    for key in 0..=255 {
        for mods in every_mods() {
            // Cursor movement and scrolling (0x21 to 0x28) are handled before the table is
            // asked, except for the page keys with Ctrl, which now move between tabs.
            let paging = matches!(key, 0x21 | 0x22) && mods.ctrl;
            if !(0x21..=0x28).contains(&key) || paging {
                // Added since, as Notepad++ has them.
                let added = match (key, mods.ctrl, mods.shift, mods.alt) {
                    (0x52, true, false, false) => Some("file.reload"),
                    (0x08, false, false, true) => Some("edit.undo"),
                    _ => changed(key, mods.ctrl, mods.shift, mods.alt),
                };
                let was = before(key, mods.ctrl, mods.shift, mods.alt);
                assert!(added.is_none() || was.is_none());
                let want = if key == 0x53 && mods.ctrl && mods.shift && !mods.alt {
                    // The sole reassignment: Shift used to be ignored for Save.
                    assert_eq!(was, Some("file.save"));
                    Some("file.save_all")
                } else {
                    added.or(was)
                };
                assert_eq!(command(Chord { mods, key }), want, "{}", Chord { mods, key });
            }
        }
    }
}
