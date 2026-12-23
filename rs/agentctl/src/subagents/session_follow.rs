//! Follow an observed conversation change only within one pinned native process lifetime.
use super::*;

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    pub(crate) fn follow_observed_session(&self, agent_name: &str) -> Result<bool> {
        let initial = self.load(agent_name)?;
        // #2124: a Codex record that names no session at all is an initial
        // capture, not a rotation: start could not see the rollout before
        // the first prompt, so the watch observes it after the first turn
        // from the pinned pane's own report, exactly as a rotation is
        // observed. An asserted (operator-named) session is never followed,
        // in any form (#1603 agentctl-orphaned-harness): a spec-only
        // session is a named conversation, not an initial capture.
        let initial_capture = initial.recorded_session_selectors().is_empty();
        if initial.harness != "codex"
            || initial.harness_anchor().is_none()
            || initial.lifecycle != "running"
            || initial.paused
            || initial.goal_session_id.is_some()
            || initial.resume.is_some()
            || (!initial_capture
                && initial
                    .native_session
                    .as_ref()
                    .is_none_or(|native| native.source != "observed"))
        {
            return Ok(false);
        }
        let pane = initial
            .pane_id
            .as_deref()
            .ok_or_else(|| fail("missing pane"))?;
        let info = self.client.pane_info(pane)?;
        if !initial_capture && session_matches(&initial, &info) {
            return Ok(false);
        }
        let _locks = self.try_record_locks(agent_name, "session follow")?;
        let mut record = self.load(agent_name)?;
        // The queue rebinds before the record saves, so a restart
        // journal or a departure the load doesn't know has to stop
        // the follow here. The watcher reports this lane's error in
        // its session_follow rows and judges the rest, which is why
        // a skip travels as an error rather than a quiet `false`.
        match self.record_write_pin(&record.name, &record.token) {
            Ok(None) => {}
            Ok(Some(reason)) => {
                return Err(fail(format!("session follow skipped, because {reason}")))
            }
            Err(error) => {
                return Err(fail(format!(
                    "session follow skipped, because its record pins can't be read: {error}"
                )))
            }
        }
        if record.token != initial.token || record != initial {
            return Err(fail("session follow deferred: record changed"));
        }
        let anchor = record
            .harness_anchor()
            .cloned()
            .ok_or_else(|| fail("missing process pin"))?;
        // The pane's own report is the observer, as for a rotation. An
        // initial capture whose pane reports nothing yet falls back to
        // the rollout the pinned process itself holds, the same evidence
        // start trusts; no session is ever discovered from the cwd here.
        let mut from_held = false;
        let session: String = match (
            info.session_agent.as_deref(),
            info.session_value
                .as_deref()
                .filter(|id| valid_metadata_text(id)),
        ) {
            (Some("codex"), Some(value)) => value.to_owned(),
            (_, None) if initial_capture => {
                let mut probe = record.clone();
                let _ = revive::capture_held_session(&mut probe);
                match probe.native_session {
                    Some(native) if native.agent == "codex" => {
                        from_held = true;
                        native.value
                    }
                    _ => return Ok(false),
                }
            }
            _ => {
                return Err(fail(
                    "session follow requires a positively observed session",
                ))
            }
        };
        if info.agent.as_deref() != Some("codex")
            || info.terminal_id != record.terminal_id
            || info.workspace_id != record.workspace_id.as_deref().unwrap_or("")
            || !same_directory(&info.cwd, &record.cwd)
            || !self.client.verify_harness_identity(pane, &anchor)?
        {
            return Err(fail("session follow refused: pinned recipient changed"));
        }
        if self
            .identity_owner("codex", &session, Some(agent_name))?
            .is_some()
        {
            return Err(fail("session follow refused: conversation already claimed"));
        }
        let old = record.target()?;
        record.session_agent = Some("codex".into());
        record.session_value = Some(session.clone());
        record.native_session = Some(NativeSession::new("codex", &session, "observed"));
        // This follow is authoritative for the rotation it proved in
        // the pinned process (#1603 agentctl-orphaned-harness), and a
        // goal pin or resume already refused it above: the old spec's
        // session is the one selector left to clear, before the spec
        // capture that would otherwise veto the new conversation.
        record.clear_session_selectors_differing_from(Some(&session));
        // Refresh the existing process anchor's spec using supported provenance, and
        // validate it before changing the durable queue binding.
        record.launch_spec =
            self.captured_launch_spec(&record, Some(&anchor), "anchor", None, Some(&session))?;
        // A pane-reported candidate verifies unique native routing plus
        // terminal, shell and process pins. A held-rollout candidate is
        // already pinned to this record's own process (the evidence start
        // records without a routing check), so the pane-unchanged and
        // process checks below are its verification.
        if !from_held {
            self.checked_policy(&record, false)?;
        }
        if self.client.pane_info(pane)? != info
            || !self.client.verify_harness_identity(pane, &anchor)?
        {
            return Err(fail(
                "session follow refused: recipient moved during verification",
            ));
        }
        let new = record.target()?;
        // Binding first: interruption leaves sends refusing the old record. Repeating this
        // operation accepts either binding and completes the record without replaying input.
        agent::rebind_queue_after_with_runtime(
            &self.queue(agent_name)?,
            &old,
            Some(&new),
            true,
            || Ok((new.clone(), ())),
            &agent::GraceRuntime::new(Duration::from_secs(2)),
        )?;
        if let Some(reason) = self.save_skipping_pinned(&record)? {
            return Err(fail(format!("session follow skipped, because {reason}")));
        }
        Ok(true)
    }

    /// The agent's lifecycle lock (in both layouts for a layout-1 agent, as every new build
    /// locks it) and the registry's identity lock, taken without waiting: an observer never
    /// waits behind a sender or an identity writer. `what` names the caller in a refusal.
    /// The lifecycle locks are one ordinary ranked attempt on the whole set
    /// (#2834): it defers when a gate of either layout is held, whatever rank
    /// this manager holds, so a session follow or bind never races a
    /// registered urgent or watcher waiter — one that resolved layout 1 and
    /// registered on both layouts' gates included — for a lock that has just
    /// freed, and a busy second lock leaves the first free. A move that went
    /// first leaves the layout-2 lock already held. Its caller retries a
    /// refusal at a later scan. The registry identity lock has no ranks and
    /// stays a plain try.
    pub(super) fn try_record_locks(&self, agent_name: &str, what: &str) -> Result<HeldLocks> {
        let location = agent_queue::registry::locate(&self.registry, agent_name)
            .map_err(|error| fail(error.to_string()))?;
        if location == agent_queue::registry::Location::Legacy {
            agent::create_private_directory(
                &agent_queue::registry::locks_directory(&self.registry),
                "agent lock collection",
                false,
                true,
            )?;
        }
        let files =
            crate::registry_layout::open_lifecycle_locks(&self.registry, agent_name, location)?;
        if !agent_queue::fsio::try_lock_exclusive_ordinary_all(
            &crate::registry_layout::ranked_lifecycle_locks(&files),
            "agent lifecycle",
        )? {
            return Err(fail(format!("{what} deferred: lifecycle busy")));
        }
        let Some(files) =
            crate::registry_layout::current_lifecycle_locks(&self.registry, agent_name, files)?
        else {
            return Err(fail(format!(
                "{what} deferred: the agent moved between registry layouts"
            )));
        };
        // Each lock joins `held` as soon as it is kept, so a refusal below releases it.
        let mut held = HeldLocks::default();
        for file in files {
            held.push(file);
        }
        let identity =
            agent::open_private_lock(&self.registry.join(".identity.lock"), "agent identity lock")?;
        identity
            .try_lock_exclusive()
            .map_err(|_| fail(format!("{what} deferred: identity busy")))?;
        held.push(identity);
        Ok(held)
    }
}
