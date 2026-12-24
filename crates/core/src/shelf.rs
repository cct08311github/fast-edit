//! What was closed and can be brought back, and the files opened lately. Both live in
//! memory only.
use crate::filelist::same_path;
use std::path::{Path, PathBuf};

/// Documents whose unsaved content is kept after closing, and the bytes of all of them.
pub const KEPT_DOCS: usize = 10;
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

/// Closed tabs, the last one first out. `T` is what the caller knows about each.
pub struct Shelf<T> {
    /// Oldest first; the flag says there is a file to go back to.
    items: Vec<(T, Content, bool)>,
}

impl<T> Default for Shelf<T> {
    fn default() -> Self {
        Shelf { items: vec![] }
    }
}

impl<T> Shelf<T> {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
    /// The oldest content goes first when there is too much of it. A tab with neither
    /// content nor file is not remembered.
    pub fn push(&mut self, tab: T, content: Content, has_file: bool) {
        let content = if content.kept().is_some_and(|n| n > KEPT_BYTES) { Content::Lost } else { content };
        if content == Content::Lost && !has_file {
            return;
        }
        self.items.push((tab, content, has_file));
        loop {
            let kept = self.items.iter().filter_map(|i| i.1.kept());
            if kept.clone().count() <= KEPT_DOCS && kept.sum::<usize>() <= KEPT_BYTES {
                break;
            }
            let Some(i) = self.items.iter().position(|i| i.1.kept().is_some()) else { break };
            if self.items[i].2 {
                self.items[i].1 = Content::Lost;
            } else {
                self.items.remove(i);
            }
        }
        while self.items.len() > CLOSED {
            let i = self.items.iter().position(|i| i.1.kept().is_none()).unwrap_or(0);
            self.items.remove(i);
        }
    }
    pub fn pop(&mut self) -> Option<(T, Content)> {
        self.items.pop().map(|(tab, content, _)| (tab, content))
    }
}

/// Files opened lately, newest first. Plain data, so that it can be written to settings.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct RecentFiles {
    pub on: bool,
    pub files: Vec<PathBuf>,
}

impl Default for RecentFiles {
    fn default() -> Self {
        RecentFiles { on: true, files: vec![] }
    }
}

impl RecentFiles {
    /// Puts a file first; the one opened longest ago makes room.
    pub fn add(&mut self, path: &Path) {
        if !self.on {
            return;
        }
        let name = path.to_string_lossy();
        self.files.retain(|p| !same_path(&p.to_string_lossy(), &name));
        self.files.insert(0, path.to_path_buf());
        self.files.truncate(RECENT);
    }
    /// Turned off, it also forgets.
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.files.clear();
        }
    }
}
