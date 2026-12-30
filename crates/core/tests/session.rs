use fastedit_core::session::{self, Entry, FileState, Session};
use fastedit_core::settings::{self, Settings};
use fastedit_core::shelf::RECENT;
use fastedit_core::tabs::{Mark, COLORS};
use fastedit_core::Enc;
use std::time::{Duration, Instant};
#[path = "support/deadline.rs"]
mod deadline;

fn file(path: &str) -> Entry {
    Entry { path: Some(path.into()), ..Entry::default() }
}

fn tabs(tabs: Vec<Entry>) -> Session {
    Session { tabs, ..Session::default() }
}

#[test]
fn two_hundred_tabs_keep_order_view_and_file_state() {
    let mut session = Session { active: 193, ..Session::default() };
    for i in 0..200 {
        let path = format!(r"C:\資料\第 {i} 份 📝.txt");
        let stamp = FileState {
            len: 1 << 36,
            modified: 1 << 55,
            id: (7, (1 << 42) + i),
            identity: Some((1 << 44, [i as u8 + 1; 16])),
            encrypted: i % 2 == 0,
        };
        session.tabs.push(Entry {
            stamp: Some(stamp),
            enc: Some(Enc::ALL[i as usize % Enc::ALL.len()]),
            top: (1 << 33) + i,
            caret: stamp.len,
            anchor: i,
            x: i as f32 + 0.5,
            crlf: i % 3 == 0,
            mark: Mark { pinned: i < 19, color: i as u8 % (COLORS + 1) },
            untitled: i as u32 + 1,
            digest: Some([i as u8; 32]),
            confirm_original: i % 4 == 1,
            local_only: i % 5 == 2,
            ..file(&path)
        });
        if i < RECENT as u64 {
            session.recent.push(path);
        }
    }
    let bytes = session.encode_generation(u64::MAX).unwrap();
    let (generation, decoded, elapsed, bytes) = deadline::within(Duration::from_millis(500), move || {
        let start = Instant::now();
        let (generation, decoded) = Session::decode_generation(&bytes).unwrap();
        (generation, decoded, start.elapsed(), bytes)
    });
    eprintln!("200 tab records ({} bytes) decoded in {elapsed:?}", bytes.len());
    assert_eq!(generation, u64::MAX);
    assert_eq!(decoded, session);
    assert_eq!(decoded.encode_generation(generation).unwrap(), bytes);
    assert!(elapsed < Duration::from_millis(500), "decoding 200 tabs took {elapsed:?}");
    for generation in [0, 1, 1 << 32] {
        let encoded = session.encode_generation(generation).unwrap();
        let (got, round_trip) = Session::decode_generation(&encoded).unwrap();
        assert_eq!(got, generation);
        assert_eq!(round_trip, session);
        assert_eq!(round_trip.encode_generation(got).unwrap(), encoded);
    }
}

#[test]
fn a_shortened_or_changed_session_never_becomes_a_different_generation() {
    let mut session = tabs(vec![file(r"C:\資料\sample.txt"), Entry {
        backup: Some([2; 16]), previous_backup: Some([1; 16]), untitled: 4,
        enc: Some(Enc::Utf8), ..Entry::default()
    }]);
    session.active = 1;
    session.recent.push(r"C:\資料\sample.txt".into());
    let mut bytes = session.encode_generation(19).unwrap();
    for i in 0..bytes.len() {
        assert!(Session::decode_generation(&bytes[..i]).is_err(), "prefix {i}");
        bytes[i] ^= 0x40;
        assert!(Session::decode_generation(&bytes).is_err(), "changed byte {i}");
        bytes[i] ^= 0x40;
    }
    assert_eq!(Session::decode_generation(&bytes).unwrap(), (19, session));
    bytes.push(0);
    assert!(Session::decode_generation(&bytes).is_err());
}

#[test]
fn case_variants_share_a_path_reservation_and_an_unrelated_draft_round_trips() {
    use fastedit_core::filelist::path_key;
    for (path, alias) in [
        (r"C:\docs\a.txt", r"\\?\c:\DOCS\A.TXT"),
        (r"C:\É\Ａ.txt", r"\\?\c:\é\ａ.TXT"),
        (r"\\host\share\a.txt", r"\\?\UNC\HOST\share\A.TXT"),
    ] {
        // Opening reserves this spelling even if the filesystem can
        // distinguish two different files. A second claim is invalid.
        assert_eq!(path_key(path), path_key(alias));
        let named = |path, id| Entry {
            stamp: Some(FileState { id: (1, id), ..FileState::default() }),
            ..file(path)
        };
        let draft = Entry { backup: Some([9; 16]), untitled: 3, ..Entry::default() };
        assert!(tabs(vec![named(path, 1), named(alias, 2), draft.clone()]).encode().is_err());
        let admitted = Session { active: 1, ..tabs(vec![named(path, 1), draft]) };
        let bytes = admitted.encode_generation(42).unwrap();
        assert_eq!(Session::decode_generation(&bytes).unwrap(), (42, admitted));
    }
}

#[test]
fn unknown_identifiers_are_never_persisted_as_known() {
    let mut entry = file(r"C:\notes");
    let old = FileState { id: (5, 6), ..FileState::default() };
    entry.stamp = Some(old);
    let legacy = tabs(vec![entry.clone()]);
    assert_eq!(Session::decode(&legacy.encode().unwrap()).unwrap(), legacy);
    for id in [(0, [1; 16]), (u64::MAX, [2; 16]), (5, [0; 16]), (6, [255; 16])] {
        entry.stamp = Some(FileState { identity: Some(id), ..old });
        assert!(tabs(vec![entry.clone()]).encode().is_err());
        let error = tabs(vec![file(r"C:\first"), entry.clone()]).encode().unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        let why = error.to_string();
        assert!(why.contains("第 2") && why.contains("識別") && !why.contains("notes"), "{why}");
    }
}

#[test]
fn empty_pending_and_detached_drafts_round_trip() {
    let draft = Entry {
        stamp: Some(FileState { len: 2, encrypted: true, ..FileState::default() }),
        enc: Some(Enc::Big5),
        caret: 10,
        anchor: 9,
        top: 8,
        backup: Some([1; 16]),
        untitled: 3,
        ..Entry::default()
    };
    for session in [Session::default(), tabs(vec![file(r"C:\pending"), draft])] {
        let bytes = session.encode().unwrap();
        assert_eq!(Session::decode_generation(&bytes).unwrap(), (0, session));
    }
    assert!(tabs(vec![Entry::default()]).encode().is_err());
    assert!(Session { active: 1, ..Session::default() }.encode().is_err());
}

#[test]
fn paths_must_name_files_on_drives_or_shares() {
    for path in [
        r"C:\a",
        "x:/資料/檔案.txt",
        r"\\server\share\a b.log",
        "//server/share/.hidden",
        r"\\?\C:\a\b",
        r"\\?\UNC\server\share\file",
        r"C:\COM10.txt",
        r"C:\pipe\ok",
        r"C:\nulled",
    ] {
        let session = Session { tabs: vec![file(path)], recent: vec![path.into()], active: 0 };
        assert_eq!(Session::decode(&session.encode().unwrap()).unwrap(), session);
    }
    for path in [
        "",
        "x.txt",
        r"C:file",
        r"\file",
        "/file",
        r"1:\file",
        r"C:\",
        r"C:\file\",
        r"C:\\a",
        r"C:\..\file",
        r"C:\a\.\file",
        "C:\\a\0b",
        "C:\\bad\nfile",
        r"C:\bad?.txt",
        r"C:\*.txt",
        r"C:\file.",
        r"C:\file ",
        r"C:\bad. \file",
        r"C:\file:ads",
        r"\\server\share\file::$DATA",
        r"\\.\pipe\item",
        r"\\.\C:\file",
        r"\\?\GLOBALROOT\Device\Null",
        r"\\?\pipe\test",
        r"\\?\UNC\host\Pipe\thing",
        r"\\host\MAILSLOT\thing",
        r"\\host\ipc$\name",
        "//host/pipe/item",
        r"\\host",
        r"\\host\share",
        r"\\host\\file",
        r"\\host\share:stream\file",
        r"\\?\C:\a/b",
        r"C:\con",
        r"C:\AUX.ext",
        r"C:\nul .log",
        r"C:\com1.bin",
        r"C:\LPT²",
        r"C:\prn\log",
        r"C:\CONIN$",
        r"C:\conout$.txt",
        r"\\?\C:\NUL",
        r"\\host\share\AUX.txt",
    ] {
        assert!(tabs(vec![file(path)]).encode().is_err(), "{path}");
        assert!(Session { recent: vec![path.into()], ..Session::default() }.encode().is_err(), "{path}");
    }
}

#[test]
fn duplicate_references_and_inconsistent_views_are_rejected() {
    let a = file(r"C:\a.txt");
    let b = file(r"\\?\c:\A.TXT");
    assert!(tabs(vec![a.clone(), b]).encode().is_err());
    let recent = vec!["//host/share/a".into(), r"\\?\UNC\HOST\share\A".into()];
    assert!(Session { recent, ..Session::default() }.encode().is_err());
    let draft = Entry { backup: Some([1; 16]), ..Entry::default() };
    assert!(tabs(vec![draft.clone(), draft]).encode().is_err());
    let pinned = Entry { mark: Mark { pinned: true, color: 1 }, ..file(r"C:\b.txt") };
    assert!(tabs(vec![a.clone(), pinned]).encode().is_err());
    for x in [f32::NAN, f32::INFINITY, f32::MAX, -1.0] {
        assert!(tabs(vec![Entry { x, ..a.clone() }]).encode().is_err());
    }
    assert!(tabs(vec![Entry { caret: 1, ..a.clone() }]).encode().is_err());
    let disk = Entry { stamp: Some(FileState { len: 12, ..FileState::default() }), ..a };
    for bad in [
        Entry { top: 13, ..disk.clone() },
        Entry { caret: 13, ..disk.clone() },
        Entry { anchor: 13, ..disk.clone() },
        Entry { stamp: Some(FileState { len: u64::MAX, ..FileState::default() }), ..disk },
    ] {
        assert!(tabs(vec![bad]).encode().is_err());
    }
}

#[test]
fn count_individual_length_and_combined_size_are_bounded() {
    assert!(Session::decode(&vec![0; session::MAX_BYTES + 1]).is_err());
    assert!(tabs((0..4097).map(|i| file(&format!(r"C:\{i}"))).collect()).encode().is_err());
    let recent = (0..=RECENT).map(|i| format!(r"C:\{i}")).collect();
    assert!(Session { recent, ..Session::default() }.encode().is_err());
    let folder = format!("{}\\", "字".repeat(255));
    let max = format!("C:\\{}{}", folder.repeat(127), "a".repeat(252));
    assert_eq!(max.encode_utf16().count(), 32767);
    assert!(tabs(vec![file(&max)]).encode().is_ok());
    assert!(tabs(vec![file(&(max + "a"))]).encode().is_err());
    assert!(tabs(vec![file(&format!("C:\\{}", "📁".repeat(128)))]).encode().is_err());
    let prefix = format!("C:\\{}", folder.repeat(120));
    let large = tabs((0..100).map(|i| file(&format!("{prefix}{i}"))).collect());
    assert!(large.encode().is_err());
}

#[test]
fn preferences_are_versioned_utf8_with_optional_bom_and_comments() {
    let default = Settings { recent: true, single_row: false, backup: true, font_size: 15 };
    assert_eq!(Settings::default(), default);
    assert_eq!(Settings::decode(b"version=1\n").unwrap(), default);
    let text = "\u{feff}# 設定\r\nversion = 1\r\n\r\n recent = false # 關閉\nsingle_row=true\nbackup=false\nfont_size=40";
    let value = Settings { recent: false, single_row: true, backup: false, font_size: 40 };
    assert_eq!(Settings::decode(text.as_bytes()).unwrap(), value);
    for value in [default, value, Settings { font_size: 8, ..default }] {
        assert_eq!(Settings::decode(&value.encode()).unwrap(), value);
    }
}

#[test]
fn stored_preferences_cannot_default_either_retention_choice_after_truncation() {
    let off = Settings { recent: false, backup: false, ..Default::default() };
    let bytes = off.encode();
    let end = [b"recent=false", b"backup=false"].into_iter().map(|field| {
        bytes.windows(field.len()).position(|w| w == field).unwrap() + field.len()
    }).max().unwrap();
    for n in 0..end {
        assert!(Settings::decode_persisted(&bytes[..n]).is_err(), "{n}");
    }
    for bad in [
        &b"version=1\nbackup=false\n# recent=true\n"[..],
        b"version=1\nrecent=false\n# backup=true\n",
        b"version=1\nrecent=false\nbackup=false\nbackup=false\n",
        b"version=1\nrecent=false\nbackup=true\nrecent=false",
        b"version=1\nrecent=false\nbackup=false\n\xff",
    ] {
        assert!(Settings::decode_persisted(bad).is_err());
    }
    assert_eq!(Settings::decode_persisted(b"version=1\n backup = false # x\nrecent=false").unwrap(), off);
    for choice in [off, Settings::default(), Settings { backup: true, ..off }, Settings { recent: true, ..off }] {
        assert_eq!(Settings::decode_persisted(&choice.encode()).unwrap(), choice);
        let recent = format!("recent={}", choice.recent);
        let backup = format!("backup={}", choice.backup);
        for (first, last) in [(&backup, &recent), (&recent, &backup)] {
            let text = format!("version=1\r\n{first}\r\n{last}");
            for i in 0..text.len() {
                assert!(Settings::decode_persisted(&text.as_bytes()[..i]).is_err(), "{first} prefix {i}");
            }
            assert_eq!(Settings::decode_persisted(text.as_bytes()).unwrap(), choice);
        }
    }
}

#[test]
fn checked_preferences_keep_privacy_flags_and_refuse_invalid_font_sizes() {
    for font_size in [0, 7, 8, 40, 41, u32::MAX] {
        let value = Settings { recent: false, single_row: true, backup: false, font_size };
        if matches!(font_size, 8 | 40) {
            let bytes = value.try_encode().unwrap();
            assert_eq!(bytes, value.encode());
            assert_eq!(Settings::decode(&bytes).unwrap(), value);
        } else {
            assert_eq!(value.try_encode().unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        }
    }
}

#[test]
fn errors_identify_the_settings_line_including_invalid_utf8() {
    let bad = |bytes: &[u8], n| {
        let error = Settings::decode(bytes).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(&format!("第 {n} 行")), "{error}");
    };
    bad(b"", 1);
    bad(b"version=2", 1);
    bad(b"version=1\n\nversion=1", 3);
    bad(b"version=1\r\nrecent=true\r\nrecent=false", 3);
    bad(b"version=1\n# \xff", 2);
    bad(b"version=1\n# \0", 2);
    for line in
        ["other=1", "recent", "backup=", "single_row=on", "font_size=7", "font_size=41", "font_size=1.5", "font_size=4294967296"]
    {
        bad(format!("version=1\n# test\n\n{line}").as_bytes(), 4);
    }
    bad(&vec![b'#'; settings::MAX_BYTES + 1], 1);
    let mut exact = Settings::default().encode();
    exact.extend_from_slice(b"\n#");
    exact.resize(settings::MAX_BYTES, b'#');
    assert_eq!(Settings::decode_persisted(&exact).unwrap(), Settings::default());
    exact.push(b'#');
    assert!(Settings::decode_persisted(&exact).is_err());
}

#[test]
fn recent_names_are_charged_once_with_their_length_fields() {
    let prefix = format!("C:\\{}", format!("{}\\", "字".repeat(255)).repeat(127));
    let mut session = Session::default();
    for i in 0..RECENT {
        session.recent.push(format!("{prefix}recent-{i}"));
    }
    let recent = session.recent.iter().map(|p| 4 + p.len()).sum::<usize>();
    let mut paths = 0;
    for i in 0..session::MAX_TABS {
        let name = format!("{prefix}tab-{i}");
        let next = paths + name.len();
        if !session::fits(i + 1, next + recent) {
            assert!(session::fits(i + 1, next));
            assert!(session::fits(i, paths + recent));
            let bytes = session.encode().unwrap();
            assert!(bytes.len() > session::MAX_BYTES - 2 * prefix.len());
            assert_eq!(Session::decode(&bytes).unwrap(), session);
            return;
        }
        session.tabs.push(file(&name));
        paths = next;
    }
    panic!("expected to reach the byte limit before the tab limit");
}
