//! FastEdit's actions. The wire format, message limits and named pipe
//! belong to the shared fast-protocol crate.
mod location;
mod network;
mod status;

#[cfg(test)]
mod samples;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod listener;
#[cfg(windows)]
mod open;

#[cfg(windows)]
pub(crate) use launch::{launch, Start};
#[cfg(windows)]
use listener::Listener;
#[cfg(windows)]
pub(crate) use open::{Batch, Destination};

#[cfg(windows)]
const ACTIONS: &[&str] = &["open", "show", "status"];
