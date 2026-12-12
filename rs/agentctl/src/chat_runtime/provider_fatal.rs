//! The persisted latch a non-retryable provider failure leaves behind.
//!
//! A provider that marks a failure non-retryable has said reconnecting from the
//! durable cursor cannot succeed, so the bridge stops instead of reconnecting.
//! That verdict used to live only in the dying process: the unit's
//! `Restart=on-failure` started the bridge again (a transient or a drop-in with
//! no start limit, for ever), and the watch's `reset-failed` flushed the start
//! limit an installed unit does have, so each restart repeated whatever the
//! provider had just refused. For a gateway that identifies on every start,
//! that spends the whole rate-limited IDENTIFY allowance on a configuration
//! error such as a disallowed intent.
//!
//! `provider-fatal.json` in the bridge state directory is that verdict, kept.
//! It is a separate file from `provider-health.json`, whose subscription failure
//! is neither typed fatal nor tied to a configuration (and is not even reported
//! down until a second failure), and so a binary that does not know the latch
//! ignores it and an operator can delete it without editing a health record.
//! `chat run` reads it before it opens the state, so no restarter — systemd, the
//! watch, restore, a team driver, a person — can start the provider again while
//! it holds, whatever the unit is called and whatever limits it has. The watch
//! and restore read it too, for a unit whose `ExecStart` names a bridge state,
//! and report the reason instead of starting a process that would only refuse.
//!
//! Only a non-retryable backend failure latches. An unrecoverable stream gap and
//! a replaced boundary keep their own operator recovery, and a changed
//! process-phase policy asks for the restart that adopts it; latching any of
//! those would block the recovery it names.
//!
//! Recovery is one of two things, and both are named wherever the latch is
//! reported. A changed `bridge.json` is tried once: the latch holds the SHA-256
//! of the file as it was when the provider refused, so any edit — the fix, most
//! often — ends it, and a provider that still refuses writes a new one. A fix
//! outside that file changes no byte of it — a privileged intent enabled in a
//! provider portal with the same token, a token file repaired in place, another
//! process's lock released, fixed code deployed — so the operator deletes
//! `provider-fatal.json` after fixing the cause. A subscription that subscribes
//! clears the file.
//!
//! The whole file is hashed, not only the provider's fields, so an edit that
//! cannot matter (a repoint, a label) also earns one trial. One trial per edit
//! is the bound that matters, and it needs no list of fields to keep complete.
//! No secret is hashed or kept: `bridge.json` holds no token value, and the error
//! is the same bounded line `provider-health.json` already records.

use super::*;

/// The latch file, in the bridge state directory.
pub(crate) const PROVIDER_FATAL_FILE: &str = "provider-fatal.json";
/// The schema of [`ProviderFatal`].
const PROVIDER_FATAL_SCHEMA: &str = "agentctl-chat-provider-fatal/v1";
/// Room for the largest latch: JSON spells a control character in six bytes, so the
/// saved error may take six times its own size.
const MAX_PROVIDER_FATAL_BYTES: usize = 16 * 1_024;
const _: () = assert!(MAX_PROVIDER_FATAL_BYTES >= 6 * MAX_PROVIDER_ERROR_BYTES + 1_024);

/// A non-retryable provider failure, and the configuration it refused: see the
/// module documentation. A field a newer agentctl adds is read around, as in every
/// bridge record (#809 chat-bridge-json-forward-compat).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct ProviderFatal {
    /// Always `agentctl-chat-provider-fatal/v1`.
    pub(crate) schema: String,
    /// When the provider refused, in Unix milliseconds.
    pub(crate) at_millis: u64,
    /// SHA-256 of `bridge.json` as it was then, in lowercase hexadecimal.
    pub(crate) configuration_sha256: String,
    /// Why the provider refused, bounded as `provider-health.json` bounds it.
    pub(crate) error: String,
}

impl ProviderFatal {
    fn valid(&self) -> bool {
        self.schema == PROVIDER_FATAL_SCHEMA
            && self.configuration_sha256.len() == 64
            && self
                .configuration_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
            && !self.error.trim().is_empty()
            && self.error.len() <= MAX_PROVIDER_ERROR_BYTES
    }
}

/// Whether the latch in one bridge state directory holds now.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum ProviderFatalState {
    /// No latch, or one a changed `bridge.json` ended.
    Clear,
    /// The provider refused this exact `bridge.json`.
    Latched(ProviderFatal),
    /// A latch file is there and cannot be judged: it cannot be read, is not this
    /// schema, or the `bridge.json` beside it cannot be read. It holds, because a
    /// record that cannot be read is not a clear one, and the recovery named for it
    /// is the same deletion.
    Unreadable(String),
}

impl ProviderFatalState {
    /// Why nothing may start the provider in `root`, on one line and naming both
    /// recoveries, or `None` while the latch is clear. The bridge's log, the watch's
    /// finding, restore's report and `chat health` all say this, so an operator meets
    /// one wording wherever they look.
    pub(crate) fn refusal(&self, root: &Path) -> Option<String> {
        let latch = root.join(PROVIDER_FATAL_FILE);
        let recovery = format!(
            "fix the provider or its configuration first: a changed {} is tried once, and \
             for a fix outside it (a provider portal, a token file, a lock, new code) \
             delete {}",
            root.join("bridge.json").display(),
            latch.display()
        );
        match self {
            Self::Clear => None,
            Self::Latched(fatal) => Some(format!(
                "the chat provider refused this configuration and will not be started \
                 again ({}): {}; {recovery}",
                latch.display(),
                one_line(&fatal.error)
            )),
            Self::Unreadable(why) => Some(format!(
                "the chat provider's fatal latch {} cannot be read ({why}), so the \
                 provider will not be started again; {recovery}",
                latch.display()
            )),
        }
    }
}

/// `text` on one line, for a log line, a finding and a health verdict.
fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The latch in `root`, judged against the `bridge.json` there now. Read-only and
/// lock-free: both files are written whole and renamed into place, and the watch
/// must neither open a bridge state nor wait on its lock to decide not to start it.
pub(crate) fn provider_fatal_state(root: &Path) -> ProviderFatalState {
    let path = root.join(PROVIDER_FATAL_FILE);
    let fatal: ProviderFatal = match read_document(&path, MAX_PROVIDER_FATAL_BYTES) {
        Ok(fatal) => fatal,
        Err(ChatRuntimeError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {
            return ProviderFatalState::Clear;
        }
        Err(error) => return ProviderFatalState::Unreadable(one_line(&error.to_string())),
    };
    if !fatal.valid() {
        return ProviderFatalState::Unreadable("the record is inconsistent".to_owned());
    }
    match read_artifact_bytes(&root.join("bridge.json"), 1 << 20) {
        Ok(configuration) if bytes_sha256(&configuration) == fatal.configuration_sha256 => {
            ProviderFatalState::Latched(fatal)
        }
        Ok(_) => ProviderFatalState::Clear,
        Err(error) => ProviderFatalState::Unreadable(format!(
            "bridge.json cannot be read: {}",
            one_line(&error.to_string())
        )),
    }
}

/// The latch as `chat status` reports it: `null` while it is clear, the refusal and
/// the record while it holds, and the refusal alone when the record cannot be read.
/// Never an error: a damaged latch is reported, not hidden behind a failed status.
pub(crate) fn provider_fatal_status(root: &Path) -> Value {
    let state = provider_fatal_state(root);
    match (&state, state.refusal(root)) {
        (_, None) => Value::Null,
        (ProviderFatalState::Latched(fatal), Some(refusal)) => json!({
            "at_millis": fatal.at_millis,
            "configuration_sha256": fatal.configuration_sha256,
            "error": fatal.error,
            "refusal": refusal,
        }),
        (_, Some(refusal)) => json!({"unreadable": true, "refusal": refusal}),
    }
}

/// Latch the non-retryable provider failure `error` in `root`, against the
/// `bridge.json` there now, under the state lock so a repoint or a grant limit
/// rewriting that file is never hashed half way. The file as it stands is hashed
/// rather than the configuration this process loaded: a repoint during the run
/// changes `agent_name` alone and must not lose the latch. An operator who fixed
/// `bridge.json` while the bridge was still running, before it noticed the
/// refusal, is the cost: the fixed file is the one latched, and the refusal names
/// the deletion that ends it.
pub(crate) fn record_provider_fatal(root: &Path, error: &str) -> Result<ProviderFatal> {
    let state_lock = agent::open_private_lock(&root.join(".state.lock"), "chat state lock")?;
    state_lock.lock_exclusive().map_err(ChatRuntimeError::Io)?;
    let _state_lock = agent_queue::fsio::HeldLock::new(state_lock);
    let fatal = ProviderFatal {
        schema: PROVIDER_FATAL_SCHEMA.to_owned(),
        at_millis: unix_millis(),
        configuration_sha256: bytes_sha256(&read_artifact_bytes(
            &root.join("bridge.json"),
            1 << 20,
        )?),
        error: bounded_detail(error, MAX_PROVIDER_ERROR_BYTES),
    };
    write_document(&root.join(PROVIDER_FATAL_FILE), &fatal)?;
    Ok(fatal)
}

impl BridgeState {
    /// Latch a non-retryable provider failure: see [`record_provider_fatal`].
    pub(crate) fn note_provider_fatal(&self, error: &str) -> Result<ProviderFatal> {
        record_provider_fatal(&self.root, error)
    }

    /// Take the latch off, if one is there: a subscription that subscribed is the
    /// proof the refusal is over, whatever ended it.
    pub(crate) fn clear_provider_fatal(&self) -> Result<()> {
        remove_if_exists(&self.root.join(PROVIDER_FATAL_FILE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private state directory holding one private `bridge.json`.
    fn state(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "agentctl-provider-fatal-{name}-{}-{}",
            std::process::id(),
            unix_millis()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root).expect("state directory");
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).expect("private");
        configure(&root, "{\"gateway\":true}\n");
        root
    }

    fn configure(root: &Path, text: &str) {
        let path = root.join("bridge.json");
        fs::write(&path, text).expect("bridge.json");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).expect("private");
    }

    #[test]
    fn a_latch_holds_for_its_configuration_and_ends_on_an_edit_or_a_deletion() {
        let root = state("holds");
        assert_eq!(provider_fatal_state(&root), ProviderFatalState::Clear);
        assert_eq!(provider_fatal_status(&root), Value::Null);

        let fatal = record_provider_fatal(
            &root,
            "non-retryable provider failure: gateway_refused: 4014\n(disallowed intents)",
        )
        .expect("latch");
        assert_eq!(
            provider_fatal_state(&root),
            ProviderFatalState::Latched(fatal.clone())
        );
        let refusal = provider_fatal_state(&root)
            .refusal(&root)
            .expect("a refusal");
        assert!(
            refusal.contains("4014 (disallowed intents)")
                && !refusal.contains('\n')
                && refusal.contains(&format!(
                    "delete {}",
                    root.join(PROVIDER_FATAL_FILE).display()
                ))
                && refusal.contains("a changed"),
            "{refusal}"
        );
        let status = provider_fatal_status(&root);
        assert_eq!(status["configuration_sha256"], fatal.configuration_sha256);
        assert_eq!(status["refusal"], refusal);

        // The portal fix with the same token: no byte of bridge.json changes, so the
        // latch still holds until the operator deletes the file the refusal names.
        assert!(matches!(
            provider_fatal_state(&root),
            ProviderFatalState::Latched(_)
        ));
        fs::remove_file(root.join(PROVIDER_FATAL_FILE)).expect("delete the latch");
        assert_eq!(provider_fatal_state(&root), ProviderFatalState::Clear);

        // A changed configuration is tried once, and a provider that refuses it too
        // latches that file, not the old one.
        record_provider_fatal(&root, "non-retryable provider failure: 4014").expect("latch");
        configure(&root, "{\"gateway\":false}\n");
        assert_eq!(provider_fatal_state(&root), ProviderFatalState::Clear);
        let again =
            record_provider_fatal(&root, "non-retryable provider failure: 4004").expect("latch");
        assert_ne!(again.configuration_sha256, fatal.configuration_sha256);
        assert!(matches!(
            provider_fatal_state(&root),
            ProviderFatalState::Latched(_)
        ));
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn a_latch_that_cannot_be_read_holds_instead_of_reading_as_clear() {
        let root = state("unreadable");
        let latch = root.join(PROVIDER_FATAL_FILE);
        fs::write(&latch, "not json").expect("damaged latch");
        fs::set_permissions(&latch, fs::Permissions::from_mode(0o600)).expect("private");
        let state = provider_fatal_state(&root);
        assert!(
            matches!(state, ProviderFatalState::Unreadable(_)),
            "{state:?}"
        );
        assert!(
            state
                .refusal(&root)
                .is_some_and(|refusal| refusal.contains("cannot be read")),
            "{state:?}"
        );
        assert_eq!(provider_fatal_status(&root)["unreadable"], true);

        // Another schema, and a hash that is not one, are not a latch this build can
        // judge either.
        for text in [
            "{\"schema\":\"other/v1\",\"at_millis\":1,\"configuration_sha256\":\"00\",\"error\":\"x\"}",
            "{\"schema\":\"agentctl-chat-provider-fatal/v1\",\"at_millis\":1,\
             \"configuration_sha256\":\"00\",\"error\":\"x\"}",
        ] {
            fs::write(&latch, text).expect("latch");
            assert!(
                matches!(provider_fatal_state(&root), ProviderFatalState::Unreadable(_)),
                "{text}"
            );
        }
        let _ = fs::remove_dir_all(&root);
    }
}
