//! Match a moved name against open paths without touching the file system.
use fastedit_core::filelist::path_key;

pub(super) struct Redirect {
    from: String,
    to: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Match {
    Unrelated,
    InvalidSuffix,
    Target(String, bool),
}

impl Redirect {
    pub(super) fn new(from: &str, to: &str) -> Self {
        Self { from: path_key(from), to: to.to_owned() }
    }

    /// Return the new path and whether the file itself was named in the request.
    /// The caller checks the complete result against the protocol's path rules.
    pub(super) fn target(&self, original: &str) -> Match {
        let key = path_key(original);
        if key == self.from {
            return Match::Target(self.to.clone(), true);
        }
        let Some(tail) = key.strip_prefix(self.from.trim_end_matches('\\')).and_then(|s| s.strip_prefix('\\')) else {
            return Match::Unrelated;
        };

        // Both Unicode lowercasing and removing an extended path prefix can
        // change byte offsets. Count separators from the end instead.
        let depth = tail.matches('\\').count();
        let Some((boundary, _)) = original.rmatch_indices(['\\', '/']).nth(depth) else {
            return Match::InvalidSuffix;
        };
        let mut target = self.to.trim_end_matches('\\').to_owned();
        for part in original[boundary + 1..].split(['\\', '/']) {
            // A local path need not have come through the protocol. Never
            // rebase a parent reference, rooted path or drive designator.
            if part.is_empty() || part.ends_with(['.', ' ']) || part.contains(':') {
                return Match::InvalidSuffix;
            }
            target.push('\\');
            target.push_str(part);
        }
        Match::Target(target, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_exact_names_descendants_and_unrelated_paths() {
        let redirect = Redirect::new(r"C:\A", r"D:\New");
        assert_eq!(redirect.target(r"\\?\c:\a"), Match::Target(r"D:\New".into(), true));
        assert_eq!(redirect.target("c:/a/Sub/File.TXT"), Match::Target(r"D:\New\Sub\File.TXT".into(), false));
        for other in [r"C:\ab\file", r"C:\a.txt", r"C:\", r"D:\a\file", r"C:\other\a\file"] {
            assert_eq!(redirect.target(other), Match::Unrelated, "{other}");
        }
    }

    #[test]
    fn preserves_the_suffix_even_when_case_changes_utf8_lengths() {
        let redirect = Redirect::new(r"C:\Été\İ", r"D:\新");
        let expected = r"D:\新\İmage\範例😀.TXT";
        for path in [r"c:\été\İ\İmage\範例😀.TXT", r"\\?\C:\ÉTÉ\İ\İmage\範例😀.TXT"] {
            assert_eq!(redirect.target(path), Match::Target(expected.into(), false));
        }
    }

    #[test]
    fn drive_and_share_roots_have_one_separator_at_the_join() {
        let drive = Redirect::new(r"C:\", r"\\Host\Share");
        assert_eq!(drive.target(r"\\?\c:\One"), Match::Target(r"\\Host\Share\One".into(), false));
        let share = Redirect::new(r"\\host\share", r"D:\");
        assert_eq!(share.target(r"\\?\uNc\HOST\Share\Sub\One"), Match::Target(r"D:\Sub\One".into(), false));
        assert_eq!(share.target(r"\\host\shared\One"), Match::Unrelated);
    }

    #[test]
    fn a_matched_but_unsafe_suffix_is_distinct_from_an_unrelated_path() {
        let redirect = Redirect::new(r"C:\a", r"D:\New");
        assert_ne!(redirect.target(r"\\?\C:\a\file."), redirect.target(r"C:\ab\file."));
    }

    #[test]
    fn cannot_rebase_an_escaping_or_rooted_suffix() {
        let redirect = Redirect::new(r"C:\a", r"D:\New");
        for path in [
            r"C:\a\..\file", "C:/a/sub/../file", r"C:\a\.. \file", r"C:\a\\file",
            r"C:\a\E:\file", r"\\?\C:\a\file.", r"\\?\C:\a\sub \file",
        ] {
            assert_eq!(redirect.target(path), Match::InvalidSuffix, "{path}");
        }
    }
}
