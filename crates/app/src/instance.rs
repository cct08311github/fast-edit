//! FastEdit's actions. The wire format, message limits and named pipe
//! belong to the shared fast-protocol crate.
mod location;
mod network;
mod status;

#[cfg(test)]
mod samples;
