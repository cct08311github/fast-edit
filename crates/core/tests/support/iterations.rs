use std::env::VarError;

/// A mistyped CI count must fail visibly instead of shortening the run.
pub fn parse(input: Result<String, VarError>, default: u64) -> Option<u64> {
    match input {
        Err(VarError::NotPresent) => Some(default),
        Ok(s) if s.bytes().all(|c| c.is_ascii_digit()) => s.parse().ok().filter(|&n| n > 0),
        _ => None,
    }
}

pub fn get(name: &str, default: u64) -> u64 {
    parse(std::env::var(name), default).unwrap_or_else(|| panic!("{name} must be a positive integer"))
}
