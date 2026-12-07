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

/// A name or path as it may be shown: token-shaped segments become their
/// `sha256:<12 hex>` markers. A token is a `<10+ digits>-<digits>`
/// generation or exactly 32 lowercase hex; longer hex runs (commit SHAs,
/// digests) are not tokens and stay readable. This is the one scan both
/// agentctl editions and this crate share.
#[must_use]
pub fn display_token_shapes(text: &str) -> String {
    use sha2::{Digest, Sha256};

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
            if run.len() == 32 {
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

/// A path as it may be shown in an error: only components under a
/// token-bearing directory (`archive`, `.revives`, `.renames`,
/// `.abandoned`, or an `.orphan-` entry) are masked, so an error never
/// prints a record token while commits, digests and queue message ids
/// elsewhere in a path stay readable.
#[must_use]
pub fn display_path(path: &Path) -> String {
    let mut out = String::new();
    let mut token_bearing = false;
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        if matches!(
            text.as_ref(),
            "archive" | ".revives" | ".renames" | ".abandoned"
        ) {
            token_bearing = true;
            if !out.is_empty() && !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(&text);
            continue;
        }
        if !out.is_empty() && !out.ends_with('/') {
            out.push('/');
        }
        if token_bearing || text.starts_with(".orphan-") {
            out.push_str(&display_token_shapes(&text));
        } else {
            out.push_str(&text);
        }
    }
    if out.is_empty() {
        path.display().to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_token_shapes_matches_the_shared_table() {
        // #2743: the one shared fixture, also read by both agentctl editions.
        use sha2::{Digest, Sha256};

        let cases = include_str!("../../agentctl/testdata/token_shape_cases.txt");
        for line in cases.lines().filter(|line| !line.trim().is_empty()) {
            let (raw, shown) = line.split_once('\t').expect("tab-separated case");
            let shown = {
                let mut out = shown.to_owned();
                while let Some(at) = out.find("<marker:") {
                    let end = out[at..].find('>').expect("marker placeholder") + at;
                    let token = &out[at + "<marker:".len()..end];
                    let marker = format!(
                        "sha256:{:.12}",
                        format!("{:x}", Sha256::digest(token.as_bytes()))
                    );
                    out.replace_range(at..=end, &marker);
                }
                out
            };
            assert_eq!(display_token_shapes(raw), shown, "{raw}");
        }
        // A queue message id in a queue path is not a token.
        assert_eq!(
            display_path(Path::new(
                "/registry/agents/worker/queue/inbox/1796397645818201107-3660124.json"
            )),
            "/registry/agents/worker/queue/inbox/1796397645818201107-3660124.json"
        );
    }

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
