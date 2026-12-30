//! Closed tabs and their discarded edits stay in memory only. When enabled,
//! recent file names can also appear in the session. On disable or clear,
//! the application updates the current session and cleans its fallback.
use crate::filelist::same_path;
use std::path::{Path, PathBuf};

/// Documents whose unsaved content is kept after closing, the bytes of each at most, and
/// the bytes of all of them.
pub const KEPT_DOCS: usize = 10;
pub const KEPT_DOC: usize = 16 << 20;
pub const KEPT_BYTES: usize = 64 << 20;
/// Closed tabs remembered at all.
pub const CLOSED: usize = 100;
/// Files remembered as opened lately.
pub const RECENT: usize = 10;

/// Where the content of a closed tab is now.
#[derive(PartialEq, Eq, Debug)]
pub enum Content {
    /// In its file.
    Disk,
    /// Here: it was given up without saving.
    Kept(Vec<u8>),
    /// It was given up and is too much to keep; only the file is left.
    Lost,
}

impl Content {
    fn kept(&self) -> Option<usize> {
        match self {
            Content::Kept(b) => Some(b.len()),
            _ => None,
        }
    }
}

/// Which documents would keep their content, given the size of each, the one closed last
/// first: each small enough, until one is more than there is room for; all older than
/// that would be pushed out. So that nothing is copied only to be thrown away.
pub fn fits(sizes: impl IntoIterator<Item = u64>) -> Vec<bool> {
    let (mut docs, mut bytes, mut full) = (0, 0, false);
    let each = |n: u64| {
        if n > KEPT_DOC as u64 {
            return false;
        }
        full |= docs == KEPT_DOCS || bytes + n > KEPT_BYTES as u64;
        if !full {
            (docs, bytes) = (docs + 1, bytes + n);
        }
        !full
    };
    sizes.into_iter().map(each).collect()
}

/// Closed tabs, the last one first out. `T` is what the caller knows about each.
pub struct Shelf<T> {
    /// Oldest first.
    items: Vec<(T, Content)>,
    generation: u64,
}

impl<T> Default for Shelf<T> {
    fn default() -> Self {
        Shelf { items: vec![], generation: 0 }
    }
}

impl<T> Shelf<T> {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    /// Would clearing the list discard a recoverable edit, even a
    /// deletion that left the document empty?
    pub fn has_content(&self) -> bool {
        self.items.iter().any(|(_, content)| content.kept().is_some())
    }
    pub fn clear(&mut self) {
        self.items.clear();
        self.generation = self.generation.wrapping_add(1);
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    /// Retry a disconnected file after the other entries, never ahead of a draft
    /// or after the person has cleared the list. Retries carry no document bytes.
    pub fn retry(&mut self, tab: T, lost: bool, generation: u64) {
        if self.generation == generation && self.items.len() < CLOSED {
            self.items.insert(0, (tab, if lost { Content::Lost } else { Content::Disk }));
        }
    }
    /// The oldest content goes first when there is too much of it. The tab is remembered
    /// all the same, so that bringing it back can say what became of it.
    pub fn push(&mut self, tab: T, content: Content) {
        let content = if content.kept().is_some_and(|n| n > KEPT_DOC) { Content::Lost } else { content };
        self.items.push((tab, content));
        loop {
            let kept = self.items.iter().filter_map(|i| i.1.kept());
            if kept.clone().count() <= KEPT_DOCS && kept.sum::<usize>() <= KEPT_BYTES {
                break;
            }
            let Some(i) = self.items.iter().position(|i| i.1.kept().is_some()) else { break };
            self.items[i].1 = Content::Lost;
        }
        while self.items.len() > CLOSED {
            let i = self.items.iter().position(|i| i.1.kept().is_none()).unwrap_or(0);
            self.items.remove(i);
        }
    }
    /// What `pop` would give.
    pub fn peek(&self) -> Option<&(T, Content)> {
        self.items.last()
    }
    pub fn pop(&mut self) -> Option<(T, Content)> {
        self.items.pop()
    }
}

/// The list an outstanding operation may update. Never stored in the session.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct RecentGeneration(u64);

/// Files opened lately, newest first. Only recordable names go into a session.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RecentFiles {
    pub on: bool,
    pub files: Vec<PathBuf>,
    generation: RecentGeneration,
}

impl Default for RecentFiles {
    fn default() -> Self {
        RecentFiles { on: true, files: vec![], generation: RecentGeneration::default() }
    }
}

impl RecentFiles {
    pub fn generation(&self) -> RecentGeneration {
        self.generation
    }
    pub fn clear(&mut self) {
        self.files.clear();
        self.generation.0 = self.generation.0.wrapping_add(1);
    }
    /// A save can cross several background jobs and confirmation dialogs.
    /// Only its original request can select the list it will update.
    pub fn add_if_current(&mut self, path: &Path, requested: RecentGeneration) {
        if self.generation == requested {
            self.add(path);
        }
    }

    /// Puts a file first; the one opened longest ago makes room.
    pub fn add(&mut self, path: &Path) {
        // A name that cannot be written down exactly would open something else.
        if !self.on || path.to_str().is_none() {
            return;
        }
        let name = path.to_string_lossy();
        self.files.retain(|p| !same_path(&p.to_string_lossy(), &name));
        self.files.insert(0, path.to_path_buf());
        self.files.truncate(RECENT);
    }
    /// Turned off, it also forgets.
    pub fn set_on(&mut self, on: bool) {
        if self.on != on || !on {
            self.clear();
        }
        self.on = on;
    }
}

#[cfg(all(test, unix))]
mod names {
    use super::*;
    use std::os::unix::ffi::OsStrExt;

    #[test]
    fn a_name_that_is_not_text_is_not_listed() {
        let mut recent = RecentFiles::default();
        recent.add(Path::new("kept"));
        recent.add(Path::new(std::ffi::OsStr::from_bytes(b"lost\xff")));
        assert_eq!(recent.files, [PathBuf::from("kept")]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clear_can_lose_even_an_empty_document_below_the_top_entry() {
        let mut shelf = Shelf::default();
        assert!(!shelf.has_content());
        shelf.push(1, Content::Lost);
        shelf.push(2, Content::Disk);
        assert!(!shelf.has_content());
        let generation = shelf.generation();
        for bytes in [vec![], vec![1, 2]] {
            shelf.push(3, Content::Kept(bytes.clone()));
            shelf.push(4, Content::Disk);
            assert!(shelf.has_content());
            assert_eq!(shelf.pop(), Some((4, Content::Disk)));
            assert!(shelf.has_content());
            assert_eq!(shelf.pop(), Some((3, Content::Kept(bytes))));
            assert!(!shelf.has_content());
        }
        assert_eq!(shelf.generation(), generation);
        shelf.push(5, Content::Kept(vec![]));
        shelf.clear();
        assert!(!shelf.has_content());
    }
}
