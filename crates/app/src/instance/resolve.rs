//! Where an asked-for path really leads. Links are read, never followed, and
//! whatever cannot be told is left for the person to decide.
use super::network::Drives;

const LINKS: usize = 16;

/// What looking along a local path, one part at a time, found.
pub(super) enum Walk {
    Direct,
    /// The first link met: where its name ends in the path, and what it says.
    Link { end: usize, target: String },
    Unsure(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Resolved {
    /// A direct local path with no link on the way.
    Local(String),
    Network(String),
    /// A known drive expanded to a path outside the protocol. Consent
    /// to an unknown location must not make that name usable.
    Invalid,
    Unsure(&'static str),
}

pub(super) fn resolve(
    name: &str,
    drives: &mut Drives,
    mut walk: impl FnMut(&str, &mut Drives) -> Walk,
    volume: impl Fn(&str, &mut Drives) -> Option<u8>,
) -> Resolved {
    let mut at = name.to_owned();
    for links in 0..=LINKS {
        match drives.remote(&at) {
            Some(host) if host.is_empty() => return Resolved::Unsure("無法判斷磁碟的種類"),
            Some(_) => {
                let unc = if at.starts_with(r"\\") { Some(at) } else { drives.mapped(&at) };
                return unc.map_or(Resolved::Unsure("無法確認網路磁碟的實際位置"), Resolved::Network);
            }
            None => {}
        }
        // SUBST first: it is another name for a folder.
        let Some(actual) = drives.actual(&at) else { return Resolved::Invalid };
        match walk(&actual, drives) {
            Walk::Direct => return Resolved::Local(actual),
            Walk::Unsure(why) => return Resolved::Unsure(why),
            Walk::Link { end, target } => match substitute(&actual, end, &target, |v| volume(v, drives)) {
                Some(next) if links < LINKS => at = next,
                Some(_) => break,
                None => return Resolved::Unsure("無法判斷連結指向哪裡"),
            },
        }
    }
    Resolved::Unsure("連結層數過多")
}

/// `path` (`X:\…`) with the link that ends at `end` replaced by its target.
fn substitute(path: &str, end: usize, target: &str, volume: impl FnOnce(&str) -> Option<u8>) -> Option<String> {
    let (link, rest) = (path.get(..end)?, path.get(end..)?);
    let drive = path.get(..2)?;
    let prefixed = target.strip_prefix(r"\\?\").or_else(|| target.strip_prefix(r"\??\"));
    let plain = prefixed.unwrap_or(target);
    // `/` also separates: it could make a server's name look like a local one.
    if plain.is_empty() || plain.contains('/') {
        return None;
    }
    let target = if plain.starts_with("Volume{") {
        // As in the handle reader, a bare relative name is not a volume.
        prefixed?;
        let (name, below) = plain.split_once('\\').unwrap_or((plain, ""));
        format!(r"{}:\{below}", char::from(volume(name)?))
    } else if let Some(t) = prefixed {
        match t.get(..4) {
            Some(unc) if unc.eq_ignore_ascii_case(r"UNC\") => format!(r"\\{}", &t[4..]),
            _ if t.get(1..3) == Some(r":\") => t.to_owned(),
            _ => return None,
        }
    } else {
        target.to_owned()
    };
    let mut parts = Vec::new();
    let (root, below, mut can_ascend) = if let Some(unc) = target.strip_prefix(r"\\") {
        let mut parts = unc.splitn(3, '\\');
        let (host, share) = (parts.next()?, parts.next()?);
        (format!(r"\\{host}\{share}"), parts.next().unwrap_or(""), false)
    } else if target.get(1..3) == Some(r":\") {
        (target[..2].to_owned(), &target[3..], false)
    } else if target.contains(':') || target.starts_with('\\') {
        // Match the handle reader: a relative substitute cannot be
        // rooted. Never infer that an NT name is a local folder.
        return None;
    } else {
        let parent = link.get(3..link.rfind('\\')?).unwrap_or("");
        if !parent.is_empty() {
            parts.extend(parent.split('\\'));
        }
        (drive.to_owned(), target.as_str(), true)
    };
    // Only the original parent chain was walked. An unexamined child
    // could redirect elsewhere, so never erase it by folding a later "..".
    for part in below.strip_suffix('\\').unwrap_or(below).split('\\') {
        match part {
            "" if below.is_empty() => {}
            "." if can_ascend => {}
            ".." if can_ascend => { parts.pop()?; }
            "" | "." | ".." => return None,
            part => {
                can_ascend = false;
                parts.push(part);
            }
        }
    }
    if !rest.is_empty() {
        parts.push(rest.strip_prefix('\\')?);
    }
    let name = match (parts.is_empty(), root.starts_with('\\')) {
        (true, true) => root,
        _ => format!(r"{root}\{}", parts.join(r"\")),
    };
    fast_protocol::is_path_accepted(&name).then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn drives() -> Drives {
        let mut d = Drives::simulated(b'C', r"\Device\HarddiskVolume2");
        d.set(b'D', r"\Device\HarddiskVolume3");
        d.set(b'S', r"\??\C:\sub");
        d.set(b'N', r"\Device\Mup\host\share");
        d.set(b'R', r"\Device\RamDisk");
        d
    }

    fn follow(name: &str, links: &[(&str, &str)]) -> Resolved {
        let walk = |path: &str, _: &mut Drives| {
            links
                .iter()
                .find(|(link, _)| path == *link || path.strip_prefix(link).is_some_and(|r| r.starts_with('\\')))
                .map_or(Walk::Direct, |(link, target)| Walk::Link { end: link.len(), target: (*target).into() })
        };
        resolve(name, &mut drives(), walk, |v, _| (v == "Volume{a}").then_some(b'D'))
    }

    #[test]
    fn local_links_and_subst_end_at_a_direct_local_path() {
        let local = |name: &str| Resolved::Local(name.into());
        assert_eq!(follow(r"C:\a\file", &[]), local(r"C:\a\file"));
        assert_eq!(follow(r"S:\file", &[]), local(r"C:\sub\file"));
        for (target, actual) in [
            (r"D:\data", r"D:\data\x\file"),
            (r"\\?\D:\data\", r"D:\data\x\file"),
            (r"\??\D:\", r"D:\x\file"),
            (r"\\?\Volume{a}\", r"D:\x\file"),
            (r"\??\Volume{a}\data", r"D:\data\x\file"),
            (r"..\other", r"C:\other\x\file"),
            ("next", r"C:\a\next\x\file"),
            (r"\??\C:\top", r"C:\top\x\file"),
            (r"S:\deeper", r"C:\sub\deeper\x\file"),
        ] {
            assert_eq!(follow(r"C:\a\link\x\file", &[(r"C:\a\link", target)]), local(actual), "{target}");
        }
    }

    #[test]
    fn only_the_checked_parents_of_a_relative_link_can_be_removed() {
        for target in [
            r"Volume{a}\data", r"D:\sub\..\file", r"\\?\D:\sub\..\file",
            r"\??\Volume{a}\sub\..\file", r"\\host\share\sub\..\file",
            r"\\?\UNC\host\share\.\file", r"D:\.\file", r"sub\..\file",
            r"..\sub\..\file", r"..\..\..\above",
        ] {
            assert!(matches!(follow(r"C:\a\b\link", &[(r"C:\a\b\link", target)]), Resolved::Unsure(_)), "{target}");
        }
        for (target, actual) in [
            (r"..\..\other", r"C:\other\end"),
            (r".\..\other", r"C:\a\other\end"),
            (r".", r"C:\a\b\end"),
        ] {
            assert_eq!(follow(r"C:\a\b\link\end", &[(r"C:\a\b\link", target)]), Resolved::Local(actual.into()), "{target}");
        }
    }

    #[test]
    fn links_to_a_server_are_reported_not_followed() {
        for (target, unc) in [
            (r"\\?\UNC\host\share\dir", r"\\host\share\dir\file"),
            (r"\\host\share", r"\\host\share\file"),
            (r"N:\dir", r"\\host\share\dir\file"),
        ] {
            assert_eq!(follow(r"C:\link\file", &[(r"C:\link", target)]), Resolved::Network(unc.into()), "{target}");
        }
    }

    #[test]
    fn whatever_cannot_be_told_is_left_to_the_person() {
        for target in [r"\\?\GLOBALROOT\Device\x", r"\Device\Mup\host\share", r"\\?\Volume{b}\", r"D:relative", r"..\..\..\out", r"\\.\pipe\x", "/top", "//host/share", r"\/host\share", "../x", r"\\?\D:/x"] {
            assert!(matches!(follow(r"C:\a\link", &[(r"C:\a\link", target)]), Resolved::Unsure(_)), "{target}");
        }
        let blocked = resolve(r"C:\a", &mut drives(), |_, _| Walk::Unsure("看不到"), |_, _| None);
        assert_eq!(blocked, Resolved::Unsure("看不到"));
        assert!(matches!(follow(r"R:\file", &[]), Resolved::Unsure(_)));
        assert!(matches!(follow(r"Q:\file", &[]), Resolved::Unsure(_)));
        assert_eq!(follow(r"C:\loop\file", &[(r"C:\loop", r"C:\loop")]), Resolved::Unsure("連結層數過多"));
    }

    #[test]
    fn sixteen_links_are_followed_and_no_more() {
        for (count, ends) in [(LINKS, true), (LINKS + 1, false)] {
            let mut n = 0;
            let walk = |_: &str, _: &mut Drives| {
                n += 1;
                if n > count { Walk::Direct } else { Walk::Link { end: 4, target: r"C:\b".into() } }
            };
            assert_eq!(matches!(resolve(r"C:\a\file", &mut drives(), walk, |_, _| None), Resolved::Local(_)), ends);
        }
    }

    #[test]
    fn dos_device_namespaces_do_not_refer_to_local_folders() {
        for target in [
            r"\top",
            r"\DosDevices2\file",
            r"\DosDevices\UNC\host\share",
            r"\dosdevices\Z:",
            r"\DoSdEvIcEs\name",
            r"\GLOBAL??\UNC\host\share",
        ] {
            assert!(
                matches!(follow(r"C:\a", &[(r"C:\a", target)]), Resolved::Unsure(_)),
                "{target}"
            );
        }
        assert_eq!(
            follow(r"C:\a", &[(r"C:\a", r"\??\C:\DosDevices2\file")]),
            Resolved::Local(r"C:\DosDevices2\file".into())
        );
    }

    #[test]
    fn invalid_substitutions_stop_before_walking_any_component() {
        let mut d = drives();
        for dir in ["..", "bad.", "bad ", "file:stream", "COM1", &"a".repeat(256)] {
            d.set(b'S', &format!(r"\??\C:\{dir}"));
            let result = resolve(r"S:\file", &mut d, |_, _| panic!("walked {dir}"), |_, _| None);
            assert_eq!(result, Resolved::Invalid);
        }
    }
}
