//! A few widgets for Windows desktop tools: scrollbar, buttons, messages and a command
//! list. State and layout are plain Rust that describes each frame as a list of shapes;
//! only
//! the `d2d` module and the Windows half of `ime` call Windows.
#![warn(missing_docs)]
#![cfg_attr(not(windows), forbid(unsafe_code))]

#[cfg(windows)]
pub mod d2d;
pub mod icons;
pub mod ime;
pub mod input;
pub mod paint;
pub mod theme;
pub mod widgets;
