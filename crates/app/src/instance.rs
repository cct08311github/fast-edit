//! FastEdit's actions. The wire format, message limits and named pipe
//! belong to the shared fast-protocol crate.
mod location;
mod move_commit;
mod redirect;
#[cfg(any(windows, test))]
mod replay;
mod network;
#[cfg(any(windows, test))]
mod reparse;
#[cfg(windows)]
pub(crate) use reparse::read as link_target;
mod resolve;
mod status;

#[cfg(test)]
mod samples;
#[cfg(test)]
mod reply_frame;
#[cfg(windows)]
mod launch;
#[cfg(windows)]
mod listener;
#[cfg(windows)]
pub(crate) mod local;
#[cfg(windows)]
mod movement;
#[cfg(windows)]
pub(crate) use movement::same_saved;
#[cfg(windows)]
pub(crate) use network::local_disk_name;
#[cfg(windows)]
mod open;

#[cfg(windows)]
pub(crate) use launch::{launch, Start};
#[cfg(windows)]
pub(crate) use listener::Listener;
#[cfg(all(windows, test))]
pub(crate) use listener::request;
#[cfg(windows)]
pub(crate) use open::{session_questions, Batch, Destination, SessionQuestions};

#[cfg(any(windows, test))]
const ACTIONS: &[&str] = &["open", "show"];
