//! Typed failures at an external agent runtime boundary.
use std::fmt;
/// Input remains queued because its target is not ready.
pub const EXIT_BUSY: i32 = 75;
/// Input may have been submitted and is quarantined rather than replayed.
pub const EXIT_TIMEOUT: i32 = 76;
/// A permanent configuration failure that restarting the same unit cannot
/// heal (`EX_CONFIG`, #3094 bridge-herdr-path): `chat run` exits with it
/// at startup, and bridge units carry `RestartPreventExitStatus=78`.
pub const EXIT_CONFIG: i32 = 78;
/// What an adapter failure means for input that was being written.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdapterErrorKind {
    /// The runtime is unavailable or answered in a way that cannot be verified.
    Unavailable,
    /// Herdr refused input because the pane no longer held the expected terminal;
    /// nothing was written.
    ExpectationFailed,
    /// The pane stopped holding the verified recipient before an input effect.
    RecipientChanged,
    /// Nothing was typed, so the prompt remains safe to retry.
    NotStaged,
    /// Input was written, then the pane failed its recipient check: it may have
    /// reached another program.
    ProbableMisroute,
    /// Input reached the wrong program, which was interrupted and told to ignore it;
    /// the message was not delivered to its recipient and may be retried.
    MisrouteRecovered,
    /// The caller cancelled the runtime call before it finished, as a stopping service does.
    /// It means for input what an unavailable runtime does.
    Cancelled,
    /// Every candidate for the configured executable is proved absent,
    /// not a regular file, or not executable by this caller (#3094
    /// bridge-herdr-path). Only the resolver proves this; an
    /// uninspectable candidate, a call that could not start or a path
    /// that could not be canonicalized stays unavailable, because the
    /// next try may answer differently.
    ExecutableMissing,
}
/// Adapter failure with a stable process exit code.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AdapterError {
    message: String,
    kind: AdapterErrorKind,
}
impl AdapterError {
    /// Record an unavailable runtime or unverifiable runtime response.
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::Unavailable, message)
    }
    /// Record a Herdr refusal of input whose expected terminal did not match.
    pub fn expectation_failed(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::ExpectationFailed, message)
    }
    /// Record a recipient check that failed around an input effect.
    pub fn recipient_changed(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::RecipientChanged, message)
    }
    /// Record a refusal that happened before anything was typed.
    pub fn not_staged(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::NotStaged, message)
    }
    /// Record input that was written before its recipient check failed.
    pub fn probable_misroute(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::ProbableMisroute, message)
    }
    /// Record input that reached the wrong program, which was told to ignore it.
    pub fn misroute_recovered(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::MisrouteRecovered, message)
    }
    /// Record a runtime call that its caller cancelled before it finished.
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::Cancelled, message)
    }
    /// Record a configured executable with no executable regular-file candidate.
    pub fn executable_missing(message: impl Into<String>) -> Self {
        Self::with_kind(AdapterErrorKind::ExecutableMissing, message)
    }
    fn with_kind(kind: AdapterErrorKind, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            kind,
        }
    }
    /// What the failure means for input that was being written.
    pub const fn kind(&self) -> AdapterErrorKind {
        self.kind
    }
    /// Human-readable failure detail.
    pub fn message(&self) -> &str {
        &self.message
    }
    /// Unavailable runtime status (`EX_UNAVAILABLE`).
    pub const fn exit_code(&self) -> i32 {
        69
    }
}
impl fmt::Display for AdapterError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.message)
    }
}
impl std::error::Error for AdapterError {}
/// Result of a runtime adapter operation.
pub type Result<T> = std::result::Result<T, AdapterError>;
/// One fixed label for a launch failure, safe beside an environment.
///
/// A record whose launch carried caller or profile environment omits
/// the raw error, because a terminal host may echo a value back. The
/// omission used to take the reason with it, so a later reader saw
/// only `launch_failed` (#3087 muse-identity-launch-failed). This
/// returns one of the fixed labels below, chosen by agentctl's own
/// phrases, and never any part of `message`. The other edition's
/// `launch_failure_class` is the same table.
pub fn launch_failure_class(message: &str) -> &'static str {
    const CLASSES: &[(&str, &[&str])] = &[
        ("waiting: hooks trust", &["waiting: hooks trust"]),
        (
            "workspace trust prompt",
            &["trust prompt", "waiting for human attention"],
        ),
        (
            "readiness timeout",
            &[
                "did not reach a verified idle composer",
                "did not reach an idle screen",
                "did not reach a recognisable composer",
                "startup timeout",
                "did not return to a wrkslots-boxed shell",
                "did not return to its shell prompt",
            ],
        ),
        (
            "process exited",
            &["exited during startup", "died during startup"],
        ),
        (
            "native session identity",
            &[
                "native session",
                "native conversation",
                "expected exactly one live pane for session",
            ],
        ),
        (
            "process identity",
            &[
                "foreground process",
                "identity changed",
                "multiple matching custom harness processes",
                "custom process",
                "no slot relay program",
                "not running behind the slot relay",
                "relayed harness process changed",
            ],
        ),
        (
            "pane or workspace identity",
            &[
                "refusing pane",
                "workspace identity",
                "another workspace",
                "pane_not_found",
                "no longer owns its recorded pane",
                "is already registered as",
                "different pane identity",
                "expected exact pane",
            ],
        ),
        (
            "executable",
            &["executable", "ELF image", "needs its runtime"],
        ),
        (
            "terminal host unavailable",
            &[
                "pane process-info",
                "pane read",
                "pane get",
                "pane run",
                "herdr returned",
                "Herdr response",
                "cannot invoke Herdr",
                "control command timed out",
                "server_unavailable",
                "tab create",
                "workspace list",
                "workspace get",
            ],
        ),
    ];
    CLASSES
        .iter()
        .find(|(_, phrases)| phrases.iter().any(|phrase| message.contains(phrase)))
        .map_or("other launch failure", |(label, _)| *label)
}

#[cfg(test)]
mod tests {
    use super::launch_failure_class;

    #[test]
    fn launch_failure_class_keeps_the_reason_and_never_the_message() {
        let secret = "literal-sensitive-value";
        for (message, label) in [
            (
                format!("pane p1 is waiting: hooks trust ({secret})"),
                "waiting: hooks trust",
            ),
            (
                format!("muse workspace trust prompt requires human attention {secret}"),
                "workspace trust prompt",
            ),
            (
                format!("custom harness \"muse\" did not reach a verified idle composer {secret}"),
                "readiness timeout",
            ),
            (
                format!("the slot relay program in pane p1 exited during startup {secret}"),
                "process exited",
            ),
            (
                format!("started agent native session changed during identity commit {secret}"),
                "native session identity",
            ),
            (
                format!("custom harness \"muse\" is not the foreground process {secret}"),
                "process identity",
            ),
            (
                format!("refusing pane p1: cwd is elsewhere {secret}"),
                "pane or workspace identity",
            ),
            (
                format!("refusing unsafe muse executable {secret}"),
                "executable",
            ),
            (
                format!("pane read p1: server_unavailable {secret}"),
                "terminal host unavailable",
            ),
            (
                format!("something else entirely {secret}"),
                "other launch failure",
            ),
        ] {
            assert_eq!(launch_failure_class(&message), label);
            assert!(!launch_failure_class(&message).contains(secret));
        }
    }
}
