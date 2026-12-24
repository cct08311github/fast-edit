#![forbid(unsafe_code)]
//! Editor engine with no UI or Win32 dependency, so it can be tested anywhere.
pub mod document;
pub mod encoding;
pub mod rows;
pub mod search;
pub mod source;
pub mod tree;

pub use document::{Document, EditKind};
pub use encoding::Enc;
pub use source::{Access, LineIndex, Source, SMALL_FILE};
pub use tree::Snapshot;
