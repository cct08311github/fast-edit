#![forbid(unsafe_code)]
//! Editor engine with no UI or Win32 dependency, so it can be tested anywhere.
#[cfg(not(target_pointer_width = "64"))]
compile_error!("offsets are 64-bit; only 64-bit systems are supported");

pub mod backup;
pub mod batch;
pub mod convert;
pub mod document;
pub mod drag;
pub mod encoding;
pub mod filelist;
pub mod keys;
pub mod pieces;
pub mod pool;
pub mod rows;
pub mod search;
pub mod session;
pub mod settings;
pub mod shelf;
pub mod showing;
pub mod source;
pub mod tabs;
pub mod tabstrip;
pub mod theme;
pub mod timing;
pub mod tree;
pub mod watchplan;

pub use document::{Document, EditKind};
pub use encoding::Enc;
pub use showing::Showing;
pub use source::{Access, LineIndex, Source, SMALL_FILE};
pub use tree::Snapshot;
