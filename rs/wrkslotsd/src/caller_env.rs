//! The caller's environment, handed on to a child process.
//!
//! `std::env::vars` panics on a name or value that isn't UTF-8. Such a
//! variable is legal, so it reaches the child unchanged, as it does from
//! the Python edition.

use std::ffi::OsString;

/// The caller's variables whose name `keep` accepts, unchanged. A name
/// that isn't UTF-8 is judged with its bad bytes replaced.
pub(crate) fn caller_env(
    keep: impl Fn(&str) -> bool,
) -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os().filter(move |(name, _)| keep(&name.to_string_lossy()))
}
