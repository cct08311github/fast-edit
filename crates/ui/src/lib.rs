//! A few widgets for Windows desktop tools: scrollbar, buttons, a text field frame,
//! lists, a command list and messages. State and layout are plain Rust that describes
//! each frame as a list of shapes; only the `d2d` module and the Windows half of `ime` call Windows.
#![warn(missing_docs)]
#![cfg_attr(not(windows), forbid(unsafe_code))]

#[cfg(test)]
mod contrast_tests;
#[cfg(windows)]
pub mod d2d;
#[cfg(test)]
mod fake;
// The gallery sheet, which the contrast test reads, names the crate from outside.
#[cfg(test)]
extern crate self as fast_ui;
pub mod icons;
pub mod ime;
pub mod input;
pub mod paint;
pub mod theme;
pub mod widgets;
