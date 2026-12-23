//! Live Muse pane model changes (#2988 agentctl-live-model-change).
//!
//! This is a direct typed operation, never a queued prompt and never text
//! shape inferred by `send`. It pastes one command into a verified idle
//! composer, presses Enter once, and records metadata only after Muse's
//! strict answer and footer prove the switch.

use super::*;

const MODEL_ANSWER_TIMEOUT: Duration = Duration::from_secs(20);

fn uncertain(message: String) -> AgentError {
    AgentError::PossiblySubmitted(agent::UndeliveredMessage {
        message,
        message_id: "live-model".to_owned(),
        artifact: PathBuf::from("visible pane; inspect with agentctl read NAME"),
        still_queued: false,
        blocked_id: None,
    })
}

fn new_answers(
    baseline: &[MuseModelAnswer],
    current: Vec<MuseModelAnswer>,
) -> Vec<MuseModelAnswer> {
    let mut old = baseline.to_vec();
    current
        .into_iter()
        .filter(|answer| match old.iter().position(|seen| seen == answer) {
            Some(index) => {
                old.remove(index);
                false
            }
            None => true,
        })
        .collect()
}

impl<A: ManagedApi + ?Sized> ManagedAgents<'_, A> {
    /// Change an idle Muse pane's model now and update its record (#2988).
    pub fn set_model_live(&self, agent_name: &str, model: &str) -> Result<Value> {
        self.set_model_live_with_runtime(agent_name, model, &agent::SystemRuntime::default())
    }

    pub(crate) fn set_model_live_with_runtime(
        &self,
        agent_name: &str,
        model: &str,
        runtime: &dyn agent::AgentRuntime,
    ) -> Result<Value> {
        self.set_model_live_inner(agent_name, model, runtime)
            .map_err(|error| {
                if error.to_string().contains("metadata was not updated") {
                    return error;
                }
                match error {
                    AgentError::PossiblySubmitted(mut message) => {
                        message.message.push_str("; metadata was not updated");
                        AgentError::PossiblySubmitted(message)
                    }
                    other => fail(format!("{other}; metadata was not updated")),
                }
            })
    }

    fn live_model_refusal(&self, record: &AgentRecord) -> Option<String> {
        let name = &record.name;
        if record.is_cloud() {
            return Some(format!(
                "agent {name:?} is an agentcloud session; set-model and restart do not patch \
                 the cloud session model; start a new cloud session with the model"
            ));
        }
        if record.is_headless() {
            return Some(format!(
                "agent {name:?} is headless; --live changes a Muse pane only; use plain \
                 set-model, then the console or a wrapper restart"
            ));
        }
        if record.harness != "muse" {
            return Some(match record.harness.as_str() {
                "claude" | "codex" => format!(
                    "agent {name:?} runs {}; agentctl has no proved direct live model form \
                     and success answer for it; use plain set-model, then agentctl restart \
                     {name} --when-idle",
                    record.harness
                ),
                other => format!(
                    "agent {name:?} runs {other}; --live supports Muse panes only; change it \
                     in the pane or use its relaunch path"
                ),
            });
        }
        if record.adapter == "herdr-relay" {
            return Some(format!(
                "agent {name:?} is behind a relay; slash commands cannot be delivered there; \
                 use plain set-model, then agentctl restart {name} --when-idle"
            ));
        }
        if record.is_foreign() {
            return Some(format!(
                "agent {name:?} is an adopted foreign pane; agentctl does not type model \
                 commands into it; change it in the pane"
            ));
        }
        if record.mode != "interactive"
            || !matches!(record.adapter.as_str(), "herdr" | "herdr-pane" | "tmux")
        {
            return Some(format!(
                "agent {name:?} has adapter {:?} and mode {:?}; --live needs a local \
                 interactive Muse pane",
                record.adapter, record.mode
            ));
        }
        if record.lifecycle != "running" {
            return Some(format!(
                "agent {name:?} is {}; --live needs a running Muse pane",
                record.lifecycle
            ));
        }
        None
    }

    fn refuse_live_model_queue(&self, record: &AgentRecord, queue: &Path) -> Result<()> {
        let pending = agent::pending_prompts(queue)?;
        let inflight = match fs::read_dir(queue.join("inflight")) {
            Ok(entries) => entries
                .flatten()
                .filter(|entry| entry.path().extension().is_some_and(|ext| ext == "json"))
                .count(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(fail(format!("in-flight queue cannot be read: {error}"))),
        };
        if pending.is_empty() && inflight == 0 {
            return Ok(());
        }
        Err(fail(format!(
            "agent {:?} has {} pending and {inflight} in-flight queued prompt(s); --live \
             needs an empty queue so no prompt can race the model command",
            record.name,
            pending.len()
        )))
    }

    fn set_model_live_inner(
        &self,
        agent_name: &str,
        model: &str,
        runtime: &dyn agent::AgentRuntime,
    ) -> Result<Value> {
        let _lock = self.lock(agent_name)?;
        let record = self.load(agent_name)?;
        if let Some(refusal) = self.live_model_refusal(&record) {
            return Err(fail(refusal));
        }
        crate::profiles::validate_model(&record.harness, model)?;
        let command = format!("/model {model}");
        if model.contains(['·', '…']) || crate::submission::text_refusal(&command).is_some() {
            return Err(fail(format!(
                "invalid live model {model:?}: use one model name with no control, direction, \
                 footer separator, or truncation character"
            )));
        }
        // The whole pin, before anything is typed: the load knew
        // revive and rename journals, and a restart journal or a
        // departure would otherwise only surface at the save,
        // after Muse already switched models.
        self.refuse_pinned_record("live model change", &record)?;
        record.input_allowed()?;
        self.checked_policy(&record, true)?;
        let queue = self.queue(&record.name)?;
        let workspace = WorkspaceClient {
            client: self.client,
            record: &record,
            goal_objective: Mutex::new(None),
            custom_submission: Mutex::new(None),
            queue: Some(&queue),
            registry: Some(&self.registry),
            check_prompt: true,
            expected_workspace: self.project_workspace()?,
            readback: None,
        };
        let (_pane_lock, info) =
            agent::lock_resolved_target_with_runtime(&workspace, &self.target(&record)?, runtime)?;
        let pane = info.pane_id.clone();
        self.refuse_live_model_queue(&record, &queue)?;
        let _admission = crate::pane_admission::PaneAdmission::acquire(&pane)
            .map_err(|error| fail(error.to_string()))?;
        self.refuse_live_model_queue(&record, &queue)?;
        let info = workspace.pane_info_with_runtime(&pane, runtime)?;
        if info.status != "idle" {
            return Err(fail(format!(
                "agent {:?} pane is {}, not idle; --live types only into an idle Muse pane",
                record.name, info.status
            )));
        }
        let before = workspace.verified_muse_screen(&pane, runtime)?;
        // The model command pastes into this frame, so a settings notice
        // the repair set aside redraws first and only a clean re-read may
        // take it, as in the delivery baselines (#3412
        // agentctl-muse-settings-notice). A refusal here typed nothing.
        let before = workspace.muse_screen_ready_to_type(&pane, before, runtime)?;
        if !muse_verified_process_idle_composer(&before) {
            return Err(fail(format!(
                "agent {:?} pane does not show an empty Muse editor; a draft, form, or \
                 running turn may be there",
                record.name
            )));
        }
        if !crate::turn_state::queued_ui_entries(&before).is_empty() {
            return Err(fail(format!(
                "agent {:?} pane shows queued user-interface input; let it submit before \
                 changing the model",
                record.name
            )));
        }
        let footer = muse_verified_process_footer(&before).ok_or_else(|| {
            fail(format!(
                "agent {:?} pane footer cannot be read exactly",
                record.name
            ))
        })?;
        if footer.model.ends_with('…') {
            return Err(fail(format!(
                "agent {:?} pane footer truncates its model; widen the pane before --live",
                record.name
            )));
        }
        let previous = record.declared_model();
        let (effective, effort, evidence) = if footer.model == model {
            (
                model.to_owned(),
                footer.effort.clone(),
                "the verified Muse footer already named the model; nothing was typed".to_owned(),
            )
        } else {
            self.type_live_model(&workspace, &pane, &command, model, &before, runtime)?
        };
        let mut current = self.load(&record.name)?;
        if current.token != record.token || current.pane_id != record.pane_id {
            return Err(fail(
                "the live switch was proved, but the agent record changed generation or pane",
            ));
        }
        current.model_override = Some(model.to_owned());
        current.resolved_model = Some(effective.clone());
        if effort.is_some() {
            current.effective_reasoning_effort = effort;
        }
        self.save(&current).map_err(|error| {
            fail(format!(
                "the live switch was proved, but the agent record could not be saved: {error}"
            ))
        })?;
        Ok(json!({
            "name": record.name,
            "model": model,
            "previous_model": previous,
            "effective_model": effective,
            "live": true,
            "evidence": evidence,
            "applies": "live in the Muse pane; Muse may also save a catalogued model as the user's saved default",
        }))
    }

    fn type_live_model(
        &self,
        workspace: &WorkspaceClient<'_, A>,
        pane: &str,
        command: &str,
        model: &str,
        before: &str,
        runtime: &dyn agent::AgentRuntime,
    ) -> Result<(String, Option<String>, String)> {
        if runtime.cancelled() {
            return Err(fail("live model change was cancelled before typing"));
        }
        let baseline = muse_model_answers(before);
        let guarded = workspace.guarded(runtime)?;
        guarded
            .send_text(
                pane,
                &format!("{BRACKETED_PASTE_START}{command}{BRACKETED_PASTE_END}"),
            )
            .map_err(|error| {
                if error.kind() == AdapterErrorKind::NotStaged {
                    AgentError::Client(error)
                } else {
                    uncertain(format!(
                        "uncertain: the model command paste may have reached pane {pane}: \
                         {error}; inspect the pane and do not retry automatically"
                    ))
                }
            })?;
        let started = runtime.monotonic();
        loop {
            let screen = workspace
                .verified_muse_screen(pane, runtime)
                .map_err(|error| {
                    uncertain(format!(
                        "uncertain: the model command was pasted into pane {pane}, but its editor \
                     could not be read: {error}; no Enter was sent"
                    ))
                })?;
            if muse_verified_process_turn_running(&screen)
                || !crate::turn_state::queued_ui_entries(&screen).is_empty()
            {
                return Err(uncertain(format!(
                    "uncertain: a turn or queued input appeared after the model command was \
                     pasted into pane {pane}; no Enter was sent"
                )));
            }
            if muse_verified_process_paste_is_exact_composer(&screen, command) {
                break;
            }
            if runtime.cancelled()
                || runtime.monotonic().saturating_sub(started) >= crate::submission::STAGE_IN_LOCK
            {
                return Err(uncertain(format!(
                    "uncertain: the model command did not show as the exact Muse editor in \
                     pane {pane}; no Enter or clearing key was sent"
                )));
            }
            runtime.sleep(Duration::from_millis(100));
        }
        guarded.send_keys(pane, "Enter").map_err(|error| {
            uncertain(format!(
                "uncertain: Enter may have reached the model command in pane {pane}: {error}; \
                 inspect the pane and do not retry automatically"
            ))
        })?;
        let started = runtime.monotonic();
        loop {
            if let Ok(screen) = workspace.verified_muse_screen(pane, runtime) {
                if muse_verified_process_idle_composer(&screen) {
                    let answers = new_answers(&baseline, muse_model_answers(&screen));
                    if answers.contains(&MuseModelAnswer::Unavailable) {
                        return Err(fail(
                            "Muse refused the live model change: model selection is not \
                             available for this session",
                        ));
                    }
                    // One new trailing answer, bound to the request. An
                    // exact model is named by the answer while the footer
                    // shows a display label; an alias is kept in the footer
                    // while the answer names its canonical model.
                    let sets = answers
                        .iter()
                        .filter_map(|answer| match answer {
                            MuseModelAnswer::Set(effective) => Some(effective.clone()),
                            MuseModelAnswer::Unavailable => None,
                        })
                        .collect::<Vec<_>>();
                    if let (Some(footer), [effective]) =
                        (muse_verified_process_footer(&screen), sets.as_slice())
                    {
                        if muse_trailing_model_answer(&screen)
                            == Some(MuseModelAnswer::Set(effective.clone()))
                            && (effective == model || footer.model == model)
                        {
                            return Ok((
                                effective.clone(),
                                footer.effort,
                                format!(
                                    "Muse answered Model set to {effective} and its footer \
                                     names {}",
                                    footer.model
                                ),
                            ));
                        }
                    }
                }
            }
            if runtime.cancelled()
                || runtime.monotonic().saturating_sub(started) >= MODEL_ANSWER_TIMEOUT
            {
                return Err(uncertain(format!(
                    "uncertain: Muse in pane {pane} showed no proved model answer and footer \
                     within {}s; it may have taken the command; inspect the pane and do not \
                     retry automatically; Muse may also have saved a catalogued model as the user's saved default",
                    MODEL_ANSWER_TIMEOUT.as_secs()
                )));
            }
            runtime.sleep(Duration::from_millis(250));
        }
    }
}
