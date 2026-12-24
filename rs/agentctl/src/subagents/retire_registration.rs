//! Operator-authorised retirement of stale control metadata, never a runtime stop.
use super::control::CONDITIONAL_RETIREMENT_REMEDY;
use super::*;

/// Exact-generation assertions for archiving a stale interactive registration.
#[derive(Clone, Debug)]
pub struct RetireStaleOptions {
    /// Current generation token, from status or the preserved raw record.
    pub expected_token: String,
    /// SHA-256 of the exact raw agent.json bytes.
    pub expected_record_sha256: String,
    /// SHA-256 of an incomplete revive journal; absent means do not retire a revive.
    pub expected_revive_sha256: Option<String>,
    /// Explicitly selected live candidate pane to preserve when retiring a revive.
    pub replacement_pane: Option<String>,
    /// Native session independently observed in that candidate pane.
    pub replacement_session: Option<String>,
    /// Show the checked plan without archiving metadata.
    pub dry_run: bool,
}

/// Everything the stale guards judged, in one judgement the route can
/// run again under its own locks.
struct StalePreflight {
    pinned: PinnedAgentDirectory,
    record: AgentRecord,
    bytes: Vec<u8>,
    source: PathBuf,
    archive: PathBuf,
    destination: PathBuf,
    already_archived: bool,
    proof: Value,
    transaction: Option<(PathBuf, PathBuf)>,
}

impl StalePreflight {
    fn report(&self, agent_name: &str, dry_run: bool) -> Value {
        json!({"name":agent_name, "archive":self.destination, "proof":self.proof,
            "runtime_preserved":true, "pane_closed":false, "tab_closed":false,
            "dry_run":dry_run, "already_archived":self.already_archived,
            "revive_retired":self.transaction.is_some()})
    }
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    fn stale_registration_proof(&self, record: &AgentRecord) -> Result<Value> {
        let panes = self.client.panes()?;
        let matches: Vec<_> = panes
            .iter()
            .filter(|pane| Some(&pane.pane_id) == record.pane_id.as_ref())
            .collect();
        if matches.len() > 1 {
            return Err(fail("pane census is ambiguous"));
        }
        let Some(pane) = matches.first() else {
            return Ok(json!({"kind":"pane-missing"}));
        };
        let info = self.client.pane_info(&pane.pane_id)?;
        let terminal_changed = record
            .terminal_id
            .as_ref()
            .is_some_and(|old| info.terminal_id.as_ref().is_some_and(|new| new != old));
        let session_changed = record
            .observed_session_value()
            .is_some_and(|old| info.session_value.as_deref().is_some_and(|new| new != old));
        let harness_changed = info
            .agent
            .as_deref()
            .is_some_and(|kind| kind != record.harness);
        if !terminal_changed && !session_changed && !harness_changed {
            return Err(fail("registration still matches its live pane; use normal stop for a valid registration"));
        }
        Ok(json!({"kind":"replaced-presentation", "pane": info.pane_id,
            "terminal": info.terminal_id, "session": info.session_value, "harness": info.agent}))
    }

    /// Every deterministic refusal a stale retirement can make, judged
    /// under the lifecycle and identity locks the caller holds.
    ///
    /// Stale registration can't borrow the stop preflight, since it
    /// judges `RetireStaleOptions` rather than `StopOptions`, so its
    /// guards live here as one function: the digests and token, an
    /// ambiguous current-and-archived pair, the adapter shape, the
    /// live-pane proof, the rename-journal refusal, and the revive
    /// journal transaction. The caller drops its locks before
    /// preparation, because preparation takes a lock set of its own,
    /// and the route runs this same function again under its locks,
    /// transaction and all, rather than acting on judgements made
    /// before preparation.
    ///
    /// The departing agent's revive journal is judged, never
    /// abandoned. A stop abandons a provably dead candidate, but this
    /// route exists to retire an incomplete revive under an
    /// operator's digest, and abandoning it first would change the
    /// artifacts that digest pins. A journal the operator didn't pin
    /// refuses with its remedy, exactly as it did before preparation
    /// existed.
    fn stale_registration_preflight(
        &self,
        agent_name: &str,
        options: &RetireStaleOptions,
    ) -> Result<StalePreflight> {
        if self
            .rename_journals()?
            .iter()
            .any(|journal| journal.names(&[agent_name]))
        {
            return Err(fail(
                "registration has an incomplete rename; finish the rename before retirement",
            ));
        }
        // The revive journal is judged by the operator's digest
        // below, because retiring one is this route's purpose. A
        // restart journal is nobody's pin here, so archiving the
        // registration out from under a replace refuses instead.
        if self.restart_journal_names()?.contains(agent_name) {
            return Err(refused(format!(
                "stale registration retirement refused: {agent_name:?} carries a pending \
                 restart journal (an interrupted restart, harness switch, or replace); \
                 rerun that restart, switch, or replace with the same flags first; \
                 {CONDITIONAL_RETIREMENT_REMEDY}; nothing was retired"
            )));
        }
        coordination::read_departures(&self.registry).require_clean()?;
        let source = self.directory(agent_name)?;
        let archive = self.registry.join("archive");
        let destination = archive.join(format!(
            "{agent_name}-stale-{}",
            options.expected_record_sha256
        ));
        let already_archived = destination.try_exists().map_err(|e| fail(e.to_string()))?;
        let (pinned, record, bytes) = revive::read_record_at(
            if already_archived {
                &destination
            } else {
                &source
            },
            agent_name,
        )?;
        if !revive::token(&record.token)
            || !super::token_matches(&options.expected_token, &record.token)
            || format!("{:x}", Sha256::digest(&bytes)) != options.expected_record_sha256
        {
            return Err(fail(
                "registration generation or raw record SHA-256 changed; nothing retired",
            ));
        }
        if already_archived && source.try_exists().map_err(|e| fail(e.to_string()))? {
            let (_, current, _) = revive::read_record_at(&source, agent_name)?;
            if super::token_matches(&options.expected_token, &current.token) {
                return Err(fail("both current and archived old registration exist; refusing ambiguous retirement"));
            }
        }
        if record.mode != "interactive"
            || record.backend != "herdr"
            || !matches!(
                record.adapter.as_str(),
                "herdr" | "herdr-foreign" | "herdr-pane"
            )
        {
            return Err(fail(
                "stale registration retirement supports interactive Herdr panes only",
            ));
        }
        let proof = if already_archived {
            json!({"kind":"already-archived"})
        } else {
            self.stale_registration_proof(&record)?
        };
        // Preflight the journal before the registration moves. Resume can find it beside the
        // archive if the previous invocation moved the journal before its operation directory.
        let transaction = self.retire_revive_preflight(&record, &destination, options)?;
        Ok(StalePreflight {
            pinned,
            record,
            bytes,
            source,
            archive,
            destination,
            already_archived,
            proof,
            transaction,
        })
    }

    /// Archive stale metadata under exact generation/byte pins. Never send input, signal a
    /// process, close a pane, or replay queued work. A retry finishes an interrupted archive.
    ///
    /// The real path prepares the departure first, as a stop does. A
    /// dry run prepares nothing, and a wrong digest, a live pane or an
    /// unproved journal costs nobody their span, because the extracted
    /// preflight refuses before preparation sees the lane. An
    /// already-archived repeat gets its own preparation shape, which
    /// inserts no tree node and writes no marker, since no live node
    /// would match one; reports that repeat rewrites stay rewritten
    /// even when the revive archival then fails. A live route carries
    /// the stop wrapper's nonce protocol: its inner path requires the
    /// nonce beside the pins, and a clean refusal removes only its
    /// own marker.
    pub fn retire_stale_registration(
        &self,
        agent_name: &str,
        options: &RetireStaleOptions,
    ) -> Result<Value> {
        name(agent_name)?;
        if !revive::valid_digest(&options.expected_record_sha256)
            || options
                .expected_revive_sha256
                .as_deref()
                .is_some_and(|sha| !revive::valid_digest(sha))
        {
            return Err(fail(
                "expected SHA-256 must be 64 lowercase hexadecimal digits",
            ));
        }
        // The preflight's locks drop before preparation, which takes
        // binding, designation, sorted lifecycle locks, identity and
        // the cap leaf in its own rounds.
        let judged = {
            let _lock = self.lock(agent_name)?;
            let _identity = self.identity_lock()?;
            self.stale_registration_preflight(agent_name, options)?
        };
        if options.dry_run {
            return Ok(judged.report(agent_name, true));
        }
        if judged.already_archived {
            // The generation this preflight judged, pin and exact
            // bytes included: preparation rejudges that directory
            // rather than scanning the archive for a name and
            // token, so a copy nobody judged can't move the span
            // or refuse the repeat as ambiguous.
            let preparation = self.prepare_archived_departure(
                &judged.pinned,
                &judged.record,
                &judged.bytes,
                unix_seconds(),
            )?;
            let result =
                self.retire_stale_route(agent_name, options, None, &mut Default::default());
            return Self::stale_result(result, &preparation, "none", None);
        }
        let prepared = PreparedDeparture::new(
            agent_name,
            // The operator-pinned revive journal is this route's to
            // retire, and the strict reader's one-per-name rule makes
            // the name exact. With no transaction judged, nothing is
            // owned, which also catches a journal for this name under
            // a token the preflight never looked at.
            self.prepare_departure(
                agent_name,
                &judged.record.token,
                unix_seconds(),
                None,
                judged.transaction.is_some().then_some(agent_name),
                &[],
            )?,
        )?;
        let mut outcome = StopRouteOutcome::default();
        let result = self.retire_stale_route(agent_name, options, Some(&prepared), &mut outcome);
        let (markers, warning) = self.settle_departure(&prepared, outcome);
        Self::stale_result(result, &prepared.preparation, markers, warning)
    }

    /// A stale route's answer with the departure facts it should name.
    /// Reports an already-archived repeat moved stay in the error too,
    /// since they stay rewritten when the revive archival fails.
    fn stale_result(
        result: Result<Value>,
        preparation: &coordination::DeparturePreparation,
        markers: &str,
        warning: Option<String>,
    ) -> Result<Value> {
        match result {
            Ok(mut report) => {
                if let Some(departure) = departure_document(preparation, markers) {
                    report["departure"] = departure;
                }
                if let Some(warning) = warning {
                    report["departure_warning"] = json!(warning);
                }
                Ok(report)
            }
            Err(error) => {
                let mut notes = Vec::new();
                if let Some(note) = departure_moved_note(preparation) {
                    notes.push(note);
                }
                if markers == "kept" {
                    notes.push(
                        "its departure marker stands, so rerun with the same pins to converge \
                         it, or clear it with `agentctl org departure cancel`"
                            .to_owned(),
                    );
                }
                if let Some(warning) = warning {
                    notes.push(warning);
                }
                Err(with_departure_note(
                    error,
                    (!notes.is_empty()).then(|| notes.join("; ")),
                ))
            }
        }
    }

    /// The stale route itself, under its own locks, guards and bytes.
    /// The preflight runs again here, transaction and all, and a live
    /// attempt's nonce must still stand beside those pins before
    /// anything moves.
    fn retire_stale_route(
        &self,
        agent_name: &str,
        options: &RetireStaleOptions,
        prepared: Option<&PreparedDeparture>,
        outcome: &mut StopRouteOutcome,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let _identity = self.identity_lock()?;
        let judged = self.stale_registration_preflight(agent_name, options)?;
        if let Some(prepared) = prepared {
            // A concurrent retirement that archived the lane meanwhile
            // cleared this token's markers, so the nonce check refuses
            // here and the repeat takes the already-archived shape.
            self.check_prepared_departure(
                &judged.record,
                prepared,
                "Rerun the retirement if the registration should still go",
            )?;
        }
        let StalePreflight {
            pinned,
            record,
            bytes,
            source,
            archive,
            destination,
            already_archived,
            proof: _,
            transaction,
        } = &judged;
        let report = judged.report(agent_name, false);
        if !already_archived {
            let _queues = self.queue_locks(agent_name)?;
            agent::create_private_directory(archive, "agent archive", false, false)?;
            if self.stale_registration_proof(record)? != judged.proof {
                return Err(fail(
                    "live presentation changed during retirement; nothing retired",
                ));
            }
            self.publish_pinned_directory_reporting(pinned, destination, bytes, outcome)?;
            self.raise_archived_at(destination);
        }
        if let Some((journal, operation)) = transaction {
            self.retire_revive_archive(record, destination, journal, operation, options).map_err(|error| fail(format!("registration archived at {}; revive archival incomplete: {error}; rerun with the same pins", destination.display())))?;
        }
        agent::sync_directory(archive)?;
        agent::sync_directory(source.parent().unwrap_or(&self.registry))?;
        Ok(report)
    }
}
