//! One error type for every queue, file and process-identity operation.

use std::fmt;
use std::io;
use std::path::Path;

/// What kind of failure an [`Error`] reports, for callers that branch on it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    /// A file-system call failed.
    Io,
    /// A path, file or directory failed an ownership, type or permission check.
    Unsafe,
    /// A stored document or a caller's value is malformed.
    Invalid,
    /// The message identifier already exists in some phase of the queue.
    Duplicate,
    /// The caller's waiter asked to stop before a lock was taken.
    Cancelled,
    /// A process could not be observed coherently, or is gone.
    Process,
}

/// A failure with a human-readable message.
///
/// The message is the whole diagnostic: it names the action and the path, so a caller can show
/// it as it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Error {
    kind: ErrorKind,
    message: String,
}

impl Error {
    /// A failure of `kind` described by `message`.
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// A malformed document or value.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Invalid, message)
    }

    /// A path that failed a safety check.
    pub fn unsafe_path(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Unsafe, message)
    }

    /// A process that could not be observed.
    pub fn process(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Process, message)
    }

    /// The failure's kind.
    #[must_use]
    pub const fn kind(&self) -> ErrorKind {
        self.kind
    }

    /// The failure's message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// Result type of this library.
pub type Result<T> = std::result::Result<T, Error>;

/// `cannot {action} {path}: {error}`, the message every file-system failure uses.
pub fn io_error(action: &str, path: &Path, error: io::Error) -> Error {
    Error::new(
        ErrorKind::Io,
        format!("cannot {action} {}: {error}", display_path(path)),
    )
}

/// A path as it may be shown in an error: token-shaped segments (a
/// `<nanos>-<pid>` generation or a 32+ lowercase-hex generation, as in
/// `archive/NAME-<token>` or `.revives/<token>.json`) become their
/// `sha256:<12 hex>` markers, so an error never prints a record token.
#[must_use]
pub fn display_path(path: &Path) -> String {
    use sha2::{Digest, Sha256};

    let text = path.display().to_string();
    let is_hex = |byte: u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte);
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    while index < bytes.len() {
        if is_hex(bytes[index]) {
            let start = index;
            while index < bytes.len() && is_hex(bytes[index]) {
                index += 1;
            }
            let run = &text[start..index];
            let digits = run.bytes().all(|byte| byte.is_ascii_digit());
            if digits
                && run.len() >= 10
                && index < bytes.len()
                && bytes[index] == b'-'
                && index + 1 < bytes.len()
                && bytes[index + 1].is_ascii_digit()
            {
                let mut end = index + 1;
                while end < bytes.len() && bytes[end].is_ascii_digit() {
                    end += 1;
                }
                out.push_str(&format!(
                    "sha256:{:.12}",
                    format!("{:x}", Sha256::digest(&text[start..end]))
                ));
                index = end;
                continue;
            }
            if run.len() >= 32 {
                out.push_str(&format!(
                    "sha256:{:.12}",
                    format!("{:x}", Sha256::digest(run.as_bytes()))
                ));
                continue;
            }
            out.push_str(run);
            continue;
        }
        let width = text[index..].chars().next().map_or(1, char::len_utf8);
        out.push_str(&text[index..index + width]);
        index += width;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_errors_mask_token_shaped_path_segments() {
        // #2743: a failure on a token-named path never prints the token.
        let token = "0123456789abcdef0123456789abcdef";
        let error = io_error(
            "make abandoned revive attempt private",
            Path::new(&format!("/registry/.revives/.abandoned/{token}-123")),
            io::Error::from(io::ErrorKind::PermissionDenied),
        );
        assert!(!error.to_string().contains(token), "{error}");
        assert!(error.to_string().contains("sha256:"), "{error}");
        assert_eq!(
            display_path(Path::new("/registry/agents/worker/agent.json")),
            "/registry/agents/worker/agent.json"
        );
    }
}
