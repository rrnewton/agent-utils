//! Stop recovery advice carries the generation proved at the refusal site.

use std::path::{Path, PathBuf};

use super::{AgentError, StopOptions};

/// Recovery supported by the exact state that refused a stop operation.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub enum RecoveryAction {
    /// Inspect the registry when no mutating recovery was proved safe to propose.
    #[default]
    Doctor,
    /// Retry stop with a captured generation and a record digest when required.
    Stop {
        /// Registered name proved by the refused operation.
        name: String,
        /// Exact registry generation captured before the refusal.
        token: String,
        /// SHA-256 of an adopted record that has no saved shell identity.
        record_sha256: Option<String>,
        /// Preserve the caller's request to retire an agentcloud viewer without halting.
        skip_cloud_halt: bool,
        /// Preserve the caller's --keep-slot assertion (#3000).
        keep_slot: bool,
    },
    /// Archive the captured adopted generation after independently proving its harness dead.
    RetireDeadAdoption {
        /// Registered name from the exact private record snapshot.
        name: String,
        /// Exact registry generation captured before the refusal.
        token: String,
        /// SHA-256 of the original raw record bytes.
        record_sha256: String,
        /// Preserve the caller's --keep-slot assertion (#3000).
        keep_slot: bool,
    },
    /// Archive the captured native generation after Herdr reports its agent gone.
    RetireDeadNative {
        /// Registered name from the exact private record snapshot.
        name: String,
        /// Exact registry generation captured before the refusal.
        token: String,
        /// SHA-256 of the original raw record bytes.
        record_sha256: String,
        /// Preserve the caller's --keep-slot assertion (#3000).
        keep_slot: bool,
    },
    /// Inspect the rename that reserves both names; its CLI cannot assert this token.
    Rename {
        /// Original registered name in the validated journal.
        old: String,
        /// Destination registered name in the validated journal.
        new: String,
        /// Exact generation reserved by the journal.
        token: String,
    },
    /// Inspect the pending move; its CLI cannot assert this captured token.
    Move {
        /// Registered name from the validated move intent.
        name: String,
        /// Exact generation reserved by the intent.
        token: String,
    },
    /// Finish publication or cleanup of the recorded revive transaction.
    Revive {
        /// Registered name from the validated revive journal.
        name: String,
        /// Original generation reserved by the journal.
        token: String,
    },
}

impl RecoveryAction {
    fn token(&self) -> Option<&str> {
        match self {
            Self::Doctor => None,
            Self::Stop { token, .. }
            | Self::RetireDeadAdoption { token, .. }
            | Self::RetireDeadNative { token, .. }
            | Self::Rename { token, .. }
            | Self::Move { token, .. }
            | Self::Revive { token, .. } => Some(token),
        }
    }

    /// A printed retry must not drop --keep-slot and re-hit the slot gate
    /// the caller explicitly set aside (#3000).
    pub(super) fn with_keep_slot(mut self, keep_slot: bool) -> Self {
        if keep_slot {
            match &mut self {
                Self::Stop { keep_slot, .. }
                | Self::RetireDeadAdoption { keep_slot, .. }
                | Self::RetireDeadNative { keep_slot, .. } => *keep_slot = true,
                _ => {}
            }
        }
        self
    }

    pub(super) fn for_assertions(self, options: &StopOptions) -> Self {
        if !self.valid_retirement_authority() {
            return Self::Doctor;
        }
        let digest = match &self {
            Self::Stop { record_sha256, .. } => record_sha256.as_deref(),
            Self::RetireDeadAdoption { record_sha256, .. }
            | Self::RetireDeadNative { record_sha256, .. } => Some(record_sha256.as_str()),
            _ => None,
        };
        if options.expected_token.as_deref().is_some_and(|expected| {
            !self
                .token()
                .is_some_and(|token| super::token_matches(expected, token))
        }) || options
            .expected_record_sha256
            .as_deref()
            .is_some_and(|expected| digest != Some(expected))
        {
            Self::Doctor
        } else {
            self
        }
    }

    fn arguments(&self) -> Vec<String> {
        if !self.valid_retirement_authority() {
            return vec!["doctor".to_owned()];
        }
        match self {
            Self::Doctor => vec!["doctor".to_owned()],
            Self::Stop {
                name,
                token,
                record_sha256,
                skip_cloud_halt,
                keep_slot,
            } => {
                let mut arguments = vec![
                    "stop".to_owned(),
                    name.clone(),
                    format!("--expected-token={}", super::token_marker(token)),
                ];
                if let Some(digest) = record_sha256 {
                    arguments.push("--recover-legacy-adoption".to_owned());
                    arguments.push(format!("--expected-record-sha256={digest}"));
                }
                if *skip_cloud_halt {
                    arguments.push("--skip-cloud-halt".to_owned());
                }
                if *keep_slot {
                    arguments.push("--keep-slot".to_owned());
                }
                arguments
            }
            Self::RetireDeadAdoption {
                name,
                token,
                record_sha256,
                keep_slot,
            } => {
                let mut arguments = vec![
                    "stop".to_owned(),
                    name.clone(),
                    "--retire-dead-adoption".to_owned(),
                    format!("--expected-token={}", super::token_marker(token)),
                    format!("--expected-record-sha256={record_sha256}"),
                ];
                if *keep_slot {
                    arguments.push("--keep-slot".to_owned());
                }
                arguments
            }
            Self::RetireDeadNative {
                name,
                token,
                record_sha256,
                keep_slot,
            } => {
                let mut arguments = vec![
                    "stop".to_owned(),
                    name.clone(),
                    "--retire-dead-native".to_owned(),
                    format!("--expected-token={}", super::token_marker(token)),
                    format!("--expected-record-sha256={record_sha256}"),
                ];
                if *keep_slot {
                    arguments.push("--keep-slot".to_owned());
                }
                arguments
            }
            Self::Rename { .. } | Self::Move { .. } => vec!["doctor".to_owned()],
            Self::Revive { name, token } => vec![
                "revive".to_owned(),
                name.clone(),
                format!("--expected-token={}", super::token_marker(token)),
            ],
        }
    }

    fn valid_retirement_authority(&self) -> bool {
        match self {
            Self::RetireDeadAdoption {
                name,
                token,
                record_sha256,
                ..
            }
            | Self::RetireDeadNative {
                name,
                token,
                record_sha256,
                ..
            } => {
                super::name_pattern(name)
                    && !token.is_empty()
                    && token.len() <= 80
                    && token.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
                    && valid_record_digest(record_sha256)
            }
            _ => true,
        }
    }
}

pub(super) fn valid_record_digest(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A stop refusal and the recovery action proved before that refusal.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StopFailure {
    /// The original failure, including its established process exit code.
    pub error: Box<AgentError>,
    /// Recovery captured by the operation, with doctor as the conservative default.
    pub recovery: RecoveryAction,
}

impl std::fmt::Display for StopFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

impl std::error::Error for StopFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.error.as_ref())
    }
}

/// CLI options captured before stop executes; this never reads registry state.
#[derive(Clone, Debug)]
pub(crate) struct StopContext {
    prefix: Option<Vec<String>>,
}

impl StopContext {
    pub(crate) fn new(registry: &Path, herdr_bin: &Path) -> Self {
        Self::from_directory(std::env::current_dir().ok().as_deref(), registry, herdr_bin)
    }

    /// The prefix as a command running in `directory` prints it.
    ///
    /// A caller who typed `-C` is still standing where they typed it,
    /// so the registry and a Herdr path with a directory in it both go
    /// absolute against the directory the command runs in. A relative
    /// Herdr left as given names a different program at the caller's
    /// prompt, or none, and an `agent_not_found` from the wrong Herdr
    /// is how a possibly live lane gets archived. A bare name stays a
    /// `PATH` lookup, because turning it into a path here would name a
    /// different program altogether, and a `..` stays too: the kernel
    /// follows a link before it, so folding it away could name a
    /// directory this command never opened. Making the binary absolute
    /// where the prefix is built is what covers every renderer, from
    /// stop recovery to `dead_native_recovery` and the retry and revive
    /// commands a refused `--retire-dead-native` prints.
    fn from_directory(directory: Option<&Path>, registry: &Path, herdr_bin: &Path) -> Self {
        fn unfolded(path: &Path) -> PathBuf {
            let mut out = PathBuf::new();
            for component in path.components() {
                if component != std::path::Component::CurDir {
                    out.push(component.as_os_str());
                }
            }
            if out.as_os_str().is_empty() {
                PathBuf::from("/")
            } else {
                out
            }
        }
        let absolute = |path: &Path| {
            if path.is_absolute() {
                Some(unfolded(path))
            } else {
                directory.map(|directory| unfolded(&directory.join(path)))
            }
        };
        let registry = absolute(registry);
        let herdr_bin = if herdr_bin.components().count() > 1 {
            absolute(herdr_bin)
        } else {
            Some(herdr_bin.to_path_buf())
        };
        let text = |path: &Path| {
            path.to_str()
                .filter(|value| !value.is_empty() && !value.contains('\0'))
                .map(str::to_owned)
        };
        let prefix = registry
            .as_deref()
            .and_then(text)
            .zip(herdr_bin.as_deref().and_then(text))
            .map(|(registry, herdr_bin)| {
                vec![
                    "agentctl".to_owned(),
                    format!("--registry={registry}"),
                    format!("--herdr-bin={herdr_bin}"),
                ]
            });
        Self { prefix }
    }

    /// The exact command, or `None` when no faithful one can be printed:
    /// a non-UTF-8 or empty registry or Herdr binary, or retirement
    /// authority that does not validate. Never a lossy path and never a
    /// bare command that could resolve a different registry or Herdr
    /// (#3000); callers print nothing rather than an approximation.
    pub(super) fn exact_command(&self, recovery: &RecoveryAction) -> Option<String> {
        if !recovery.valid_retirement_authority() {
            return None;
        }
        self.exact_argv(&recovery.arguments())
    }

    /// One exact copyable command from the argv after the globals, or
    /// `None` when no faithful one can be printed.
    ///
    /// Doctor's fixes (#3354 agentctl-cli-slice3) need commands stop
    /// recovery never prints, so the prefix renders an arbitrary argv
    /// rather than only a [`RecoveryAction`]. The promise doesn't
    /// move: the registry and the Herdr that was probed through stay
    /// pinned and quoted, globals stand before `adv` as the tier
    /// prescan requires, and a missing prefix or an empty or
    /// NUL-bearing word answers `None` instead of a bare or lossy
    /// approximation. Judging whether the argv itself is honest stays
    /// with the caller, exactly as it does for a recovery action.
    pub(super) fn exact_argv(&self, argv: &[String]) -> Option<String> {
        if argv.is_empty()
            || argv
                .iter()
                .any(|argument| argument.is_empty() || argument.contains('\0'))
        {
            return None;
        }
        let mut arguments = self.prefix.clone()?;
        arguments.extend(argv.iter().cloned());
        Some(
            arguments
                .iter()
                .map(|argument| shell_word(argument))
                .collect::<Vec<_>>()
                .join(" "),
        )
    }

    pub(crate) fn command(&self, recovery: &RecoveryAction) -> String {
        let (mut arguments, recovery) = match &self.prefix {
            Some(prefix) => (prefix.clone(), recovery),
            None => (vec!["agentctl".to_owned()], &RecoveryAction::Doctor),
        };
        arguments.extend(recovery.arguments());
        arguments
            .iter()
            .map(|argument| shell_word(argument))
            .collect::<Vec<_>>()
            .join(" ")
    }
}

pub(crate) fn stop_reason(error: &impl std::fmt::Display) -> String {
    // Defence in depth (#2743 r7): the reason can embed a stored
    // record error; token-shaped runs and token-bearing paths mask
    // through the shared scan like every other stderr text.
    let reason = crate::subagents::display_token_shapes(&error.to_string());
    if reason.trim().is_empty() {
        "stop refused without a reason".to_owned()
    } else {
        reason
    }
}

pub(super) fn shell_word(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_@%+=:,./-".contains(&byte))
    {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recovery_commands_quote_literal_globals_and_generation_assertions() {
        let context = StopContext::new(
            Path::new("/work/record dir/'registry'"),
            Path::new("-herdr $literal 'quoted'"),
        );
        let digest = "a".repeat(64);
        let recovery = RecoveryAction::Stop {
            name: "worker".to_owned(),
            token: "-generation".to_owned(),
            record_sha256: Some(digest.clone()),
            skip_cloud_halt: true,
            keep_slot: false,
        };
        assert_eq!(
            context.command(&recovery),
            format!(
                "agentctl '--registry=/work/record dir/'\"'\"'registry'\"'\"'' '--herdr-bin=-herdr $literal '\"'\"'quoted'\"'\"'' stop worker --expected-token={} --recover-legacy-adoption --expected-record-sha256={digest} --skip-cloud-halt",
                crate::subagents::token_marker("-generation")
            )
        );
        assert_eq!(
            context.command(&RecoveryAction::Doctor),
            "agentctl '--registry=/work/record dir/'\"'\"'registry'\"'\"'' '--herdr-bin=-herdr $literal '\"'\"'quoted'\"'\"'' doctor"
        );
    }

    #[test]
    fn pending_recovery_tokens_are_checked_even_when_the_cli_has_no_token_flag() {
        for recovery in [
            RecoveryAction::Rename {
                old: "worker".to_owned(),
                new: "reviewer".to_owned(),
                token: "original".to_owned(),
            },
            RecoveryAction::Move {
                name: "worker".to_owned(),
                token: "original".to_owned(),
            },
            RecoveryAction::Revive {
                name: "worker".to_owned(),
                token: "original".to_owned(),
            },
        ] {
            assert_eq!(
                recovery.clone().for_assertions(&StopOptions {
                    expected_token: Some("replacement".to_owned()),
                    ..StopOptions::default()
                }),
                RecoveryAction::Doctor
            );
            assert_eq!(
                recovery.clone().for_assertions(&StopOptions {
                    expected_token: Some("original".to_owned()),
                    ..StopOptions::default()
                }),
                recovery
            );
        }
    }

    #[test]
    fn legacy_digest_assertions_cannot_be_replaced_with_newly_captured_bytes() {
        let digest = "a".repeat(64);
        let recovery = RecoveryAction::Stop {
            name: "foreign".to_owned(),
            token: "original".to_owned(),
            record_sha256: Some(digest.clone()),
            skip_cloud_halt: false,
            keep_slot: false,
        };
        assert_eq!(
            recovery.clone().for_assertions(&StopOptions {
                expected_token: Some("original".to_owned()),
                recover_legacy_adoption: true,
                retire_dead_adoption: false,
                retire_dead_native: false,
                expected_record_sha256: Some(digest),
                skip_cloud_halt: false,
                discard_queued_input: false,
                keep_slot: false,
            }),
            recovery
        );
        assert_eq!(
            recovery.for_assertions(&StopOptions {
                expected_token: Some("original".to_owned()),
                recover_legacy_adoption: true,
                retire_dead_adoption: false,
                retire_dead_native: false,
                expected_record_sha256: Some("b".repeat(64)),
                skip_cloud_halt: false,
                discard_queued_input: false,
                keep_slot: false,
            }),
            RecoveryAction::Doctor
        );
    }

    #[test]
    fn dead_adoption_recovery_has_a_distinct_selector_and_checks_both_assertions() {
        let digest = "a".repeat(64);
        let action = RecoveryAction::RetireDeadAdoption {
            name: "foreign".to_owned(),
            token: "-generation".to_owned(),
            record_sha256: digest.clone(),
            keep_slot: false,
        };
        let context = StopContext::new(Path::new("/work/registry"), Path::new("literal-herdr"));
        assert_eq!(
            context.command(&action),
            format!("agentctl --registry=/work/registry --herdr-bin=literal-herdr stop foreign --retire-dead-adoption --expected-token={} --expected-record-sha256={digest}", crate::subagents::token_marker("-generation"))
        );
        assert_eq!(
            action.clone().for_assertions(&StopOptions::default()),
            action
        );
        assert_eq!(
            action.clone().for_assertions(&StopOptions {
                expected_token: Some("-generation".to_owned()),
                expected_record_sha256: Some(digest),
                retire_dead_adoption: true,
                retire_dead_native: false,
                ..StopOptions::default()
            }),
            action
        );
        for options in [
            StopOptions {
                expected_token: Some("replacement".to_owned()),
                ..StopOptions::default()
            },
            StopOptions {
                expected_record_sha256: Some("b".repeat(64)),
                ..StopOptions::default()
            },
            StopOptions {
                expected_record_sha256: Some("bad hash".to_owned()),
                ..StopOptions::default()
            },
        ] {
            assert_eq!(
                action.clone().for_assertions(&options),
                RecoveryAction::Doctor
            );
        }
    }

    #[test]
    fn dead_adoption_recovery_never_formats_malformed_captured_authority() {
        let context = StopContext::new(Path::new("/work/registry"), Path::new("literal-herdr"));
        for (name, token, digest) in [
            ("bad name", "generation".to_owned(), "a".repeat(64)),
            ("foreign", String::new(), "a".repeat(64)),
            ("foreign", "bad\0token".to_owned(), "a".repeat(64)),
            ("foreign", "A".to_owned(), "a".repeat(64)),
            ("foreign", "a".repeat(81), "a".repeat(64)),
            ("foreign", "generation".to_owned(), "A".repeat(64)),
            ("foreign", "generation".to_owned(), "a".repeat(63)),
        ] {
            let action = RecoveryAction::RetireDeadAdoption {
                name: name.to_owned(),
                token,
                record_sha256: digest,
                keep_slot: false,
            };
            assert_eq!(
                context.command(&action),
                "agentctl --registry=/work/registry --herdr-bin=literal-herdr doctor"
            );
            assert_eq!(
                action.for_assertions(&StopOptions::default()),
                RecoveryAction::Doctor
            );
        }
    }

    #[test]
    fn stop_reasons_have_a_nonempty_fallback_without_changing_error_codes() {
        for message in ["", " \t\n"] {
            let error = AgentError::Delivery(message.to_owned());
            assert_eq!(stop_reason(&error), "stop refused without a reason");
            assert_eq!(error.exit_code(), 75);
        }
        let error = crate::error::AdapterError::unavailable("control unavailable");
        assert_eq!(stop_reason(&error), "control unavailable");
        assert_eq!(error.exit_code(), 69);
    }

    #[test]
    fn unsafe_cli_context_proposes_only_the_canonical_doctor_command() {
        let context = StopContext::new(Path::new("/work/registry"), Path::new("bad\0herdr"));
        assert_eq!(
            context.command(&RecoveryAction::Revive {
                name: "worker".to_owned(),
                token: "original".to_owned(),
            }),
            "agentctl doctor"
        );
    }
    #[test]
    fn a_relative_herdr_goes_absolute_where_the_prefix_is_built() {
        // Every printed command goes through this prefix, so pinning it
        // here is what covers stop recovery, `dead_native_recovery`, and
        // the retry and revive commands together.
        let nested = Path::new("/work/project/nested");
        let context = StopContext::from_directory(
            Some(nested),
            Path::new("../.agentctl"),
            Path::new("./bin/herdr"),
        );
        assert_eq!(
            context.command(&RecoveryAction::Doctor),
            "agentctl --registry=/work/project/nested/../.agentctl \
             --herdr-bin=/work/project/nested/bin/herdr doctor"
        );
        // A `..` through a link stays, because the kernel follows the
        // link first, and a bare name stays a PATH lookup.
        let context = StopContext::from_directory(
            Some(nested),
            Path::new("/work/project/.agentctl"),
            Path::new("link/../herdr"),
        );
        assert!(
            context
                .command(&RecoveryAction::Doctor)
                .contains("--herdr-bin=/work/project/nested/link/../herdr "),
            "{}",
            context.command(&RecoveryAction::Doctor)
        );
        let context = StopContext::from_directory(
            Some(nested),
            Path::new("/work/project/.agentctl"),
            Path::new("custom-herdr"),
        );
        assert_eq!(
            context.command(&RecoveryAction::Doctor),
            "agentctl --registry=/work/project/.agentctl --herdr-bin=custom-herdr doctor"
        );
        // With no working directory to name it against, a relative
        // Herdr prints nothing exact rather than an approximation.
        let context = StopContext::from_directory(
            None,
            Path::new("/work/project/.agentctl"),
            Path::new("./bin/herdr"),
        );
        assert_eq!(context.exact_command(&RecoveryAction::Doctor), None);
        assert_eq!(context.command(&RecoveryAction::Doctor), "agentctl doctor");
    }
}
