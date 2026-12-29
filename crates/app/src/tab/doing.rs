//! What is being done to a document's file or bytes.
use super::Buffer;
use std::path::PathBuf;

impl Buffer {
    /// A save or a file operation is under way, or waits for something before it.
    pub(crate) fn writing(&self) -> bool {
        self.saving
    }

    /// The name it is going to write, if it takes one.
    pub(crate) fn saving_to(&self) -> Option<&PathBuf> {
        self.saving_to.as_ref()
    }
}

/// Puts a tab in a state for a test, without the worker that would end it.
#[cfg(test)]
impl Buffer {
    pub(crate) fn pretend_writing(&mut self, to: Option<PathBuf>) {
        (self.saving, self.saving_to) = (true, to);
    }

    pub(crate) fn pretend_idle(&mut self) {
        (self.saving, self.saving_to) = (false, None);
    }
}
