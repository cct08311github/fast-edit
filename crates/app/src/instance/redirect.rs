//! Match a moved name against open paths without touching the file system.
use fastedit_core::filelist::path_key;

pub(super) struct Redirect {
    from: String,
    to: String,
}

impl Redirect {
    pub(super) fn new(from: &str, to: &str) -> Self {
        Self { from: path_key(from), to: to.to_owned() }
    }

    /// Return the new path and whether the file itself was named in the request.
    /// The caller checks the complete result against the protocol's path rules.
    pub(super) fn target(&self, original: &str) -> Option<(String, bool)> {
        let key = path_key(original);
        if key == self.from {
            return Some((self.to.clone(), true));
        }
        let tail = key.strip_prefix(self.from.trim_end_matches('\\'))?.strip_prefix('\\')?;

        // Both Unicode lowercasing and removing an extended path prefix can
        // change byte offsets. Count separators from the end instead.
        let depth = tail.matches('\\').count();
        let (boundary, _) = original.rmatch_indices(['\\', '/']).nth(depth)?;
        let mut target = self.to.trim_end_matches('\\').to_owned();
        for part in original[boundary + 1..].split(['\\', '/']) {
            // A local path need not have come through the protocol. Never
            // rebase a parent reference, rooted path or drive designator.
            if part.is_empty() || part.ends_with(['.', ' ']) || part.contains(':') {
                return None;
            }
            target.push('\\');
            target.push_str(part);
        }
        Some((target, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_exact_names_descendants_and_unrelated_paths() {
        let redirect = Redirect::new(r"C:\A", r"D:\New");
        assert_eq!(redirect.target(r"\\?\c:\a"), Some((r"D:\New".into(), true)));
        assert_eq!(redirect.target("c:/a/Sub/File.TXT"), Some((r"D:\New\Sub\File.TXT".into(), false)));
        for other in [r"C:\ab\file", r"C:\a.txt", r"C:\", r"D:\a\file", r"C:\other\a\file"] {
            assert_eq!(redirect.target(other), None, "{other}");
        }
    }

    #[test]
    fn preserves_the_suffix_even_when_case_changes_utf8_lengths() {
        let redirect = Redirect::new(r"C:\Été\İ", r"D:\新");
        let expected = r"D:\新\İmage\範例😀.TXT";
        for path in [r"c:\été\İ\İmage\範例😀.TXT", r"\\?\C:\ÉTÉ\İ\İmage\範例😀.TXT"] {
            assert_eq!(redirect.target(path), Some((expected.into(), false)));
        }
    }

    #[test]
    fn drive_and_share_roots_have_one_separator_at_the_join() {
        let drive = Redirect::new(r"C:\", r"\\Host\Share");
        assert_eq!(drive.target(r"\\?\c:\One"), Some((r"\\Host\Share\One".into(), false)));
        let share = Redirect::new(r"\\host\share", r"D:\");
        assert_eq!(share.target(r"\\?\uNc\HOST\Share\Sub\One"), Some((r"D:\Sub\One".into(), false)));
        assert_eq!(share.target(r"\\host\shared\One"), None);
    }

    #[test]
    fn cannot_rebase_an_escaping_or_rooted_suffix() {
        let redirect = Redirect::new(r"C:\a", r"D:\New");
        for path in [r"C:\a\..\file", "C:/a/sub/../file", r"C:\a\.. \file", r"C:\a\\file", r"C:\a\E:\file"] {
            assert_eq!(redirect.target(path), None, "{path}");
        }
    }
}
