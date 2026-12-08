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

fn marker_of(token: &str) -> String {
    use sha2::{Digest, Sha256};

    format!(
        "sha256:{:.12}",
        format!("{:x}", Sha256::digest(token.as_bytes()))
    )
}

/// An archive directory segment (`NAME-<token>`) as it may be shown.
/// The token part masks fail-closed, and the mask is idempotent: an
/// already-masked segment (`NAME-sha256:<12 hex>`) is left alone, so
/// a name-aware pass and this scan produce the token's one marker
/// (#2743 r7). The token part is located from the right when it has a
/// recognisable shape (32 hex, a `<digits>-<digits>` generation, or a
/// digit-bearing tail), so dashed agent names keep their marker;
/// otherwise it falls back to masking after the first `-` (no leak,
/// marker informational). A `-stale-<record sha256>` segment holds a
/// digest, not a token, and stays readable.
fn mask_archive_segment(segment: &str) -> String {
    let is_hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    // Already masked: NAME-sha256:<12 hex>[-adopt-failed].
    if let Some(at) = segment.rfind("-sha256:") {
        let tail = &segment[at + "-sha256:".len()..];
        let digits = tail.strip_suffix("-adopt-failed").unwrap_or(tail);
        if digits.len() == 12 && digits.bytes().all(is_hex) {
            return segment.to_owned();
        }
    }
    let Some(first_dash) = segment.find('-') else {
        return segment.to_owned();
    };
    let (body, suffix) = match segment.strip_suffix("-adopt-failed") {
        Some(body) => (body, "-adopt-failed"),
        None => (segment, ""),
    };
    // A stale entry: -stale-<64 hex> at the end, under any dashed name.
    if let Some(at) = body.rfind("-stale-") {
        let digest = &body[at + "-stale-".len()..];
        if digest.len() == 64 && digest.bytes().all(is_hex) {
            return segment.to_owned();
        }
    }
    // Token part from the right: 32 hex tail, then a digits-digits
    // generation at the end, then a digit-bearing tail.
    let last_dash = body.rfind('-').unwrap_or(first_dash);
    let tail = &body[last_dash + 1..];
    let split = if tail.len() == 32 && tail.bytes().all(is_hex) {
        last_dash
    } else if let Some(generation) = digits_generation_at_end(body) {
        generation
    } else if !tail.is_empty()
        && tail.bytes().any(|b| b.is_ascii_digit())
        && tail
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        last_dash
    } else {
        first_dash
    };
    let (head, token) = (&body[..split], &body[split + 1..]);
    if token.is_empty() || token.starts_with("sha256:") {
        return segment.to_owned();
    }
    format!("{head}-{}{suffix}", marker_of(token))
}

/// The byte index of the `-` before a trailing `<digits>-<digits>`
/// generation in `body`, when the body ends with one.
fn digits_generation_at_end(body: &str) -> Option<usize> {
    let bytes = body.as_bytes();
    let mut index = bytes.len();
    while index > 0 && bytes[index - 1].is_ascii_digit() {
        index -= 1;
    }
    if index == bytes.len() || index == 0 || bytes[index - 1] != b'-' {
        return None;
    }
    let head_end = index - 1;
    let mut head_start = head_end;
    while head_start > 0 && bytes[head_start - 1].is_ascii_digit() {
        head_start -= 1;
    }
    if head_start == head_end || head_start == 0 || bytes[head_start - 1] != b'-' {
        return None;
    }
    Some(head_start - 1)
}

/// One token-bearing path component as it may be shown, failing closed:
/// the component names a generation by construction, whatever shape
/// its token has. `bearing` is the directory that makes it so.
fn mask_bearing_component(component: &str, bearing: &str) -> String {
    match bearing {
        ".revives" | ".renames" => {
            let (stem, suffix) = match component.strip_suffix(".json") {
                Some(stem) => (stem, ".json"),
                None => (component, ""),
            };
            if stem.is_empty() || stem.starts_with("sha256:") {
                component.to_owned()
            } else {
                format!("{}{suffix}", marker_of(stem))
            }
        }
        "archive" => mask_archive_segment(component),
        // `.abandoned` entries are `<token>-<pid>` directories.
        _ => {
            if component.is_empty() || component.starts_with("sha256:") {
                component.to_owned()
            } else {
                marker_of(component)
            }
        }
    }
}

/// A name or path as it may be shown: token-shaped segments become their
/// `sha256:<12 hex>` markers. A token is a `<10+ digits>-<digits>`
/// generation or exactly 32 lowercase hex; longer hex runs (commit SHAs,
/// digests) are not tokens and stay readable. Inside token-bearing
/// contexts (`archive/`, `.revives/`, `.renames/`, `.abandoned/`,
/// `archived as `) the segment after the marker is a token by
/// construction and masks regardless of shape, because loaders accept
/// unshaped `[a-z0-9-]{1,80}` tokens. This is the one scan both
/// agentctl editions and this crate share.
#[must_use]
pub fn display_token_shapes(text: &str) -> String {
    // Context pass first: mask token-bearing segments fail-closed, then
    // run the shape scan over what remains.
    const CONTEXTS: [(&str, &str); 5] = [
        (".revives/", ".revives"),
        (".renames/", ".renames"),
        (".abandoned/", ".abandoned"),
        ("archive/", "archive"),
        ("archived as ", "archive"),
    ];
    let mut masked = String::with_capacity(text.len());
    let mut rest = text;
    loop {
        let mut found: Option<(usize, usize, &str)> = None;
        for (needle, bearing) in CONTEXTS {
            let mut from = 0;
            while let Some(at) = rest[from..].find(needle) {
                let at = from + at;
                let boundary = needle == "archived as "
                    || at == 0
                    || !matches!(rest.as_bytes()[at - 1], b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-');
                if boundary {
                    if found.is_none_or(|(best, _, _)| at < best) {
                        found = Some((at, needle.len(), bearing));
                    }
                    break;
                }
                from = at + 1;
            }
        }
        let Some((at, needle_len, bearing)) = found else {
            masked.push_str(rest);
            break;
        };
        masked.push_str(&rest[..at + needle_len]);
        rest = &rest[at + needle_len..];
        // A token-bearing directory nested under another
        // (.revives/.abandoned/<token>-<secs>) re-arms the masking:
        // the directory name itself is not the token (#2743 r7).
        let mut bearing = bearing;
        loop {
            let segment_end = rest
                .find(|c: char| {
                    c.is_whitespace() || matches!(c, '/' | ')' | ']' | '"' | '\'' | ',' | ';')
                })
                .unwrap_or(rest.len());
            let segment = &rest[..segment_end];
            if matches!(segment, ".revives" | ".renames" | ".abandoned" | "archive")
                && rest[segment_end..].starts_with('/')
            {
                masked.push_str(segment);
                masked.push('/');
                bearing = segment;
                rest = &rest[segment_end + 1..];
                continue;
            }
            masked.push_str(&mask_bearing_component(segment, bearing));
            rest = &rest[segment_end..];
            break;
        }
    }
    let text = masked.as_str();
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
                out.push_str(&marker_of(&text[start..end]));
                index = end;
                continue;
            }
            if run.len() == 32 {
                out.push_str(&marker_of(run));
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
    let mut bearing: Option<&str> = None;
    for component in path.components() {
        let text = component.as_os_str().to_string_lossy();
        if matches!(
            text.as_ref(),
            "archive" | ".revives" | ".renames" | ".abandoned"
        ) {
            bearing = Some(match text.as_ref() {
                "archive" => "archive",
                ".revives" => ".revives",
                ".renames" => ".renames",
                _ => ".abandoned",
            });
            if !out.is_empty() && !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(&text);
            continue;
        }
        if !out.is_empty() && !out.ends_with('/') {
            out.push('/');
        }
        if let Some(bearing_dir) = bearing.take() {
            // Only the component naming the generation is masked, and
            // it masks fail-closed; a queue message id deeper in the
            // path stays readable. A later token-bearing directory
            // re-arms the masking.
            out.push_str(&mask_bearing_component(&text, bearing_dir));
        } else if let Some(rest) = text.strip_prefix(".orphan-") {
            // `.orphan-<token>-journal<N>` queue journals.
            let (token, suffix) = match rest.rfind("-journal") {
                Some(at)
                    if rest[at + "-journal".len()..]
                        .bytes()
                        .all(|b| b.is_ascii_digit()) =>
                {
                    (&rest[..at], &rest[at..])
                }
                _ => (rest, ""),
            };
            if token.is_empty() || token.starts_with("sha256:") {
                out.push_str(&text);
            } else {
                out.push_str(&format!(".orphan-{}{suffix}", marker_of(token)));
            }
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

    #[test]
    fn display_path_masks_only_the_generation_component() {
        // #2743 r6: a queue message id deeper under an archive stays
        // readable; a later token-bearing directory re-arms masking.
        use sha2::{Digest, Sha256};

        let token = "0123456789abcdef0123456789abcdef";
        let marker = format!(
            "sha256:{:.12}",
            format!("{:x}", Sha256::digest(token.as_bytes()))
        );
        assert_eq!(
            display_path(Path::new(&format!(
                "/r/archive/worker-{token}/queue/inbox/1796397645818201107-3660124.json"
            ))),
            format!("/r/archive/worker-{marker}/queue/inbox/1796397645818201107-3660124.json")
        );
        assert_eq!(
            display_path(Path::new(&format!(
                "/r/archive/worker-{token}/.renames/{token}.json"
            ))),
            format!("/r/archive/worker-{marker}/.renames/{marker}.json")
        );
    }
}
