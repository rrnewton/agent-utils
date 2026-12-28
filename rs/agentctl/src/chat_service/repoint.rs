//! `chat repoint`: point a bridge at another agent without restarting it (#677
//! chat-bridge-repoint). The durable request and its application live in
//! [`crate::chat_runtime`]; this module validates the target against the registry and Herdr,
//! wakes or stands in for the running service, and posts the channel notice.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::agent::{DrainOptions, QueueMessageState};
use crate::chat_runtime::{
    self, BridgeState, CommandOutboundTransport, RepointOutcome, RootMessageSubmission,
    RootMessageTransport,
};
use crate::subagents::{ManagedAgents, ManagedApi};

use super::{
    report_receipt_errors, service_log, AckQueue, ChatServiceError, CycleReport, NoteLog,
    TypingNotes, TypingWatch,
};

/// The datagram that tells a running service a repoint request is waiting.
pub(super) const REPOINT_WAKE: &str = "repoint";
/// How often `chat repoint` looks for the running service's outcome.
const OUTCOME_POLL: Duration = Duration::from_millis(100);
/// Exit status of `chat repoint` when the request is recorded but not applied yet.
pub const EXIT_PENDING: i32 = 75;
/// Exit status of `chat repoint` when the target was refused.
pub const EXIT_REFUSED: i32 = 1;

/// Check that `agent` can be the bridge's target, and give the pane it is in: registered, and
/// either a pane agent whose pane is alive with a harness Herdr recognizes (in `pane` when one is
/// named), or a headless agent whose wrapper answers, or an agentcloud agent whose session the
/// orchestrator reports active. The error says why not.
pub fn validate_target<A: ManagedApi + ?Sized>(
    manager: &ManagedAgents<'_, A>,
    agent: &str,
    pane: Option<&str>,
) -> Result<Option<String>, String> {
    let cloud = manager
        .is_cloud(agent)
        .map_err(|error| format!("{agent} is not a usable registered agent: {error}"))?;
    if cloud {
        let status = manager.status(agent).map_err(|error| {
            format!("the status of agentcloud agent {agent} is unreadable: {error}")
        })?;
        let recorded_pane = status["pane_id"].as_str().map(str::to_owned);
        if let (Some(expected), Some(recorded)) = (pane, recorded_pane.as_deref()) {
            if expected != recorded {
                return Err(format!(
                    "{agent} is an agentcloud session viewed in pane {recorded}, not {expected}; \
                     leave out --pane, or name the recorded pane"
                ));
            }
        }
        let agent_status = status["agent_status"].as_str().unwrap_or("unknown");
        return match agent_status {
            "working" | "idle" | "starting" | "waiting" => Ok(recorded_pane),
            other => Err(format!(
                "agentcloud agent {agent} is {other}{}",
                status["probe_error"]
                    .as_str()
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            )),
        };
    }
    let headless = manager
        .is_headless(agent)
        .map_err(|error| format!("{agent} is not a usable registered agent: {error}"))?;
    if headless {
        if pane.is_some() {
            return Err(format!(
                "{agent} is headless: it has no pane, so --pane cannot apply"
            ));
        }
        let status = manager.status(agent).map_err(|error| {
            format!("the status of headless agent {agent} is unreadable: {error}")
        })?;
        let agent_status = status["agent_status"].as_str().unwrap_or("unknown");
        return match agent_status {
            "working" | "idle" | "starting" => Ok(None),
            other => Err(format!(
                "headless agent {agent} is {other}{}",
                status["probe_error"]
                    .as_str()
                    .map(|error| format!(": {error}"))
                    .unwrap_or_default()
            )),
        };
    }
    let info = manager
        .pane_info(agent)
        .map_err(|error| format!("{agent}'s pane is not alive: {error}"))?;
    if let Some(expected) = pane {
        if expected != info.pane_id {
            return Err(format!(
                "{agent} is registered in pane {}, not {expected}; re-register it with \
                 `agentctl adopt` first, or leave out --pane",
                info.pane_id
            ));
        }
    }
    match info.agent.as_deref() {
        Some(_) => Ok(Some(info.pane_id)),
        None => Err(format!(
            "Herdr detects no agent harness in {agent}'s pane {}: start the agent there first, or, \
             if a program agentctl has no adapter for runs there (such as agentterm), register it \
             with `agentctl adopt NAME --pane {} --harness unknown` and repoint to that name",
            info.pane_id, info.pane_id
        )),
    }
}

/// The previous agent's queue as a repoint reads it. While the agent is registered, `inner`
/// answers. Once it has stopped, its queue lives on only in its archived records, which nothing
/// drains again: a prompt found processed there was typed, one in flight or failed may have been,
/// and one still waiting, or not there at all, never will be, so it moves.
pub(super) struct PreviousQueue<'a, A: ManagedApi + ?Sized> {
    pub(super) inner: &'a dyn chat_runtime::CoordinatorDelivery,
    pub(super) manager: &'a ManagedAgents<'a, A>,
}

impl<A: ManagedApi + ?Sized> chat_runtime::CoordinatorDelivery for PreviousQueue<'_, A> {
    fn cancelled(&self) -> bool {
        self.inner.cancelled()
    }

    fn message_state(
        &self,
        agent_name: &str,
        message_id: &str,
    ) -> Result<Option<QueueMessageState>, String> {
        let Some(queues) = self
            .manager
            .archived_queues(agent_name)
            .map_err(|error| error.to_string())?
        else {
            return self.inner.message_state(agent_name, message_id);
        };
        let mut found = None;
        for queue in queues {
            match crate::agent::message_state(&queue, message_id) {
                Ok(Some(state)) => {
                    found = Some(state);
                    break;
                }
                Ok(None) => {}
                Err(error) => {
                    return Err(format!(
                        "{agent_name} is stopped and its archived queue {} cannot be read: {error}",
                        queue.display()
                    ))
                }
            }
        }
        Ok(match found {
            Some(QueueMessageState::Pending) => Some(QueueMessageState::Cancelled),
            state => state,
        })
    }

    fn submit(
        &self,
        agent_name: &str,
        prompt: &str,
        message_id: &str,
        options: DrainOptions,
    ) -> Result<(), String> {
        self.inner.submit(agent_name, prompt, message_id, options)
    }

    fn drain(&self, agent_name: &str, options: DrainOptions) -> Result<(), String> {
        self.inner.drain(agent_name, options)
    }

    fn screen(&self, agent_name: &str) -> Result<String, String> {
        self.inner.screen(agent_name)
    }

    fn prompt_started(&self, message_id: &str) {
        self.inner.prompt_started(message_id);
    }

    fn take_uncertain_submission(&self, agent_name: &str, message_id: &str) -> bool {
        self.inner.take_uncertain_submission(agent_name, message_id)
    }

    fn withdraw(&self, agent_name: &str, message_id: &str) -> Result<bool, String> {
        self.inner.withdraw(agent_name, message_id)
    }

    fn goal_outcome(&self, agent_name: &str, message_id: &str) -> (Option<String>, Option<String>) {
        self.inner.goal_outcome(agent_name, message_id)
    }

    fn verified_submission(&self, agent_name: &str, message_id: &str) -> bool {
        // A stopped agent's proof lives in its archived queue, as its queue
        // state does (#2615 chat-receipt-reaction-missing): the newest
        // archived queue that holds the prompt at all answers for it, as
        // `message_state` reads them, so an older generation's proof never
        // receipts a newer one's bare filing.
        match self.manager.archived_queues(agent_name) {
            Ok(Some(queues)) => queues
                .iter()
                .find_map(|queue| {
                    crate::agent::message_state(queue, message_id)
                        .ok()
                        .flatten()
                        .map(|state| (queue, state))
                })
                .is_some_and(|(queue, state)| {
                    state == QueueMessageState::Processed
                        && crate::agent::verified_submission(queue, message_id)
                }),
            _ => self.inner.verified_submission(agent_name, message_id),
        }
    }
}

/// Apply the pending repoint request of `state`, if any, through `delivery`, which reads and
/// edits the previous agent's queue, and post its notice through `transport`. Gives the outcome
/// and, when the target changed, the state serving the new agent.
pub(super) fn apply_pending<A: ManagedApi + ?Sized>(
    state: &BridgeState,
    manager: &ManagedAgents<'_, A>,
    delivery: &dyn chat_runtime::CoordinatorDelivery,
    transport: Option<&mut CommandOutboundTransport>,
    applied_by: &str,
    receipts: Option<&Arc<AckQueue>>,
) -> Result<Option<(RepointOutcome, Option<BridgeState>)>, ChatServiceError> {
    let Some(request) = state.pending_repoint()? else {
        return Ok(None);
    };
    // Whether the new agent is headless or agentcloud, learned while validating it, so the
    // retargeted state does not depend on a second registry read after the outcome is recorded.
    // A headless target's marker replies are read from its event log and it is receipted
    // when its wrapper starts a prompt; a cloud target prints reply markers in its session
    // output (which the bridge reads) and is receipted when its prompt is journaled.
    let headless = std::cell::Cell::new(false);
    let cloud = std::cell::Cell::new(false);
    // A target driven by the generic rules has no transcript the bridge reads, so its marker
    // blocks are captured from its screen (#896 chat-receipt-needs-evidence, #3055).
    let unknown = std::cell::Cell::new(false);
    let validate = |agent: &str, pane: Option<&str>| {
        cloud.set(manager.is_cloud(agent).unwrap_or(false));
        unknown.set(manager.is_unknown_harness(agent).unwrap_or(false));
        let pane_id = validate_target(manager, agent, pane)?;
        headless.set(pane_id.is_none() && !cloud.get());
        Ok(pane_id)
    };
    // Through a delivery that saves the ✅ receipt of each request the
    // previous agent's queue proves admitted, as a pass does (#2615
    // chat-receipt-reaction-missing); with no worker the saved reaction
    // waits for the next service start.
    let typing = TypingNotes::default();
    let delivery = TypingWatch {
        delivery,
        notes: &typing,
        state,
        receipts,
    };
    let previous = PreviousQueue {
        inner: &delivery,
        manager,
    };
    let applied = state.apply_repoint(&request, &previous, &validate, applied_by);
    let mut report = CycleReport::default();
    report_receipt_errors(&typing, &mut report);
    NoteLog::default().log(&report);
    let outcome = applied?;
    let summary = outcome.summary();
    service_log(format_args!("agentctl: {summary}"));
    for entry in &outcome.uncertain {
        service_log(format_args!(
            "agentctl: repoint: request {} is uncertain: {}",
            entry.key, entry.detail
        ));
    }
    if let Some(transport) = transport {
        post_notice(state, transport, &summary);
    }
    if !outcome.changed_target() {
        return Ok(Some((outcome, None)));
    }
    let headless = headless.get();
    let next = state.serving(&outcome.agent_name, headless, cloud.get(), unknown.get());
    // A screen-setting pane start installed no reader to retarget (#3055), and a
    // headless target's event log is its only source: install one now, whatever that
    // setting said. An installed reader was already retargeted and is kept.
    let next = if headless {
        super::with_reply_text_reader(next, manager.registry().to_path_buf(), true, None)
    } else {
        next
    };
    Ok(Some((outcome, Some(next))))
}

/// Post `summary` as a new message in the bridge's first channel. A failure is logged only: the
/// outcome is recorded either way, and `chat repoint` prints it.
fn post_notice(state: &BridgeState, transport: &mut dyn RootMessageTransport, summary: &str) {
    let Some(channel) = state.config().channel_ids.first() else {
        return;
    };
    let request_id = match chat_runtime::random_operation_uuid() {
        Ok(id) => id,
        Err(error) => {
            service_log(format_args!("agentctl: repoint notice not posted: {error}"));
            return;
        }
    };
    // #2817: the channel notice carries the bridge tag in italics; the
    // summary's log and JSON forms keep the plain tagged text.
    let summary = chat_runtime::bridge_post_text(chat_runtime::BridgeLevel::Notice, summary);
    let submission = RootMessageSubmission {
        channel_id: channel,
        body: &summary,
        request_id: &request_id,
        context: chat_runtime::PostContext::bridge(chat_runtime::AuthorOrigin::RepointNotice),
    };
    if let Err(error) = chat_runtime::validate_root_message_submission(&submission) {
        service_log(format_args!("agentctl: repoint notice refused: {error}"));
        return;
    }
    match transport.publish_root(submission) {
        Ok(message) => service_log(format_args!(
            "agentctl: repoint notice posted to {channel} as {message}"
        )),
        Err(error) => service_log(format_args!("agentctl: repoint notice not posted: {error}")),
    }
}

/// Run `chat repoint`: validate `agent`, record the request, and have it applied: by the running
/// service, which is woken and waited for up to `wait`, or by this command when no service holds
/// the state. Gives the command's JSON result and exit status: 0 once applied, [`EXIT_REFUSED`]
/// when the target was refused, [`EXIT_PENDING`] when the service has not applied it within
/// `wait`.
pub fn repoint<A: ManagedApi + ?Sized>(
    state_root: &Path,
    manager: &ManagedAgents<'_, A>,
    agent: &str,
    pane: Option<&str>,
    requested_by: &str,
    wait: Duration,
) -> Result<(Value, i32), ChatServiceError> {
    let state = BridgeState::inspect(state_root)?;
    let _gate = state.begin_mutation()?;
    if let Err(reason) = validate_target(manager, agent, pane) {
        return Ok((
            json!({"applied": false, "refused": reason, "agent_name": agent}),
            EXIT_REFUSED,
        ));
    }
    let request = state.request_repoint(agent, pane, requested_by)?;
    let deadline = Instant::now() + wait;
    let mut woken = false;
    let mut service = false;
    // Until the request has an outcome: whenever no service holds the runner lease, apply the
    // request here, as the service would, holding the lease until the outcome is recorded; while
    // one does, wake it (once) and wait. A service that exits meanwhile, or a second command that
    // held the lease, leaves the request to this loop.
    let outcome = loop {
        if let Some(outcome) = state.repoint_outcome(request.generation)? {
            break Some(outcome);
        }
        match state.acquire_runner_lease() {
            Ok(_lease) => {
                service = false;
                let mut transport = state.outbound_transport()?;
                apply_pending(
                    &state,
                    manager,
                    manager,
                    transport.as_mut(),
                    "command",
                    None,
                )?;
                continue;
            }
            Err(_) => {
                service = true;
                if !woken {
                    woken = super::wake_service_with(state_root, REPOINT_WAKE);
                }
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(OUTCOME_POLL);
    };
    let mut result = json!({
        "request": request,
        "service_running": service,
        "service_woken": woken,
    });
    let code =
        match &outcome {
            Some(outcome) if outcome.generation != request.generation => {
                result["superseded_by"] = json!(outcome);
                result["applied"] = json!(false);
                EXIT_REFUSED
            }
            Some(outcome) => {
                result["applied"] = json!(outcome.refused.is_none());
                result["outcome"] = json!(outcome);
                result["summary"] = json!(outcome.summary());
                if outcome.refused.is_some() {
                    EXIT_REFUSED
                } else {
                    0
                }
            }
            None => {
                result["applied"] = json!(false);
                result["pending"] =
                    json!(format!(
                "the running service has not applied the request within {}s; it applies it \
                 after its current pass{}, and at its next reconciliation or start; check with \
                 `agentctl chat health --bridge-state {}`",
                wait.as_secs(),
                if woken { "" } else { " once woken (no wake socket answered)" },
                state_root.display()
            ));
                EXIT_PENDING
            }
        };
    Ok((result, code))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{mpsc, Arc};

    use super::super::{wake_service, wake_service_with, ReplyWakeListener, REPLY_WAKE_SOCKET};
    use super::*;
    use crate::client::HerdrClient;

    #[test]
    fn a_repoint_wake_sets_the_flag_and_is_not_taken_for_a_reply() {
        let root = std::env::temp_dir().join(format!("agentctl-rp-wake-{}", std::process::id()));
        crate::agent::create_private_directory(&root, "test state", false, true).expect("root");
        let (sender, wakes) = mpsc::sync_channel(4);
        let repoint = Arc::new(AtomicBool::new(false));
        let listener = ReplyWakeListener::bind(
            root.join(REPLY_WAKE_SOCKET),
            sender,
            None,
            Arc::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&repoint),
            Arc::default(),
        )
        .expect("bind the wake socket");
        assert!(wake_service_with(&root, REPOINT_WAKE));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !repoint.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            repoint.load(Ordering::SeqCst),
            "the repoint wake set the flag"
        );
        // A reply wake still reaches the reply queue, and the repoint wake did not.
        let key = "a".repeat(64);
        assert!(wake_service(&root, &key));
        assert_eq!(wakes.recv_timeout(Duration::from_secs(5)), Ok(key));
        assert!(wakes.try_recv().is_err());
        listener
            .stop(Instant::now() + Duration::from_secs(5))
            .expect("stop the listener");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// #2817: the channel notice of a repoint carries the `[agentctl]` tag,
    /// whether the summary already carries it or has no field yet in the rename.
    #[test]
    fn the_repoint_channel_notice_carries_the_agentctl_tag() {
        struct Recording {
            bodies: Vec<String>,
            contexts: Vec<chat_runtime::PostContext>,
        }
        impl RootMessageTransport for Recording {
            fn publish_root(
                &mut self,
                submission: RootMessageSubmission<'_>,
            ) -> std::result::Result<String, chat_runtime::OutboundFailure> {
                self.bodies.push(submission.body.to_owned());
                self.contexts.push(submission.context);
                Ok("spaces/example/messages/1".to_owned())
            }
        }
        let root = std::env::temp_dir().join(format!("agentctl-rp-tag-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        crate::agent::create_private_directory(&root, "test state", false, true).expect("root");
        let state = BridgeState::initialize(
            &root,
            chat_runtime::BridgeConfiguration {
                slack_workspace_url: None,
                discord_guild_id: None,
                issue_url_template: None,
                unknown: Default::default(),
                subscription_plugin: "fixture".to_owned(),
                subscription_environment: Vec::new(),
                channel_ids: vec!["spaces/example".to_owned()],
                allowed_senders: vec!["users/owner".to_owned()],
                max_grant_seconds: chat_runtime::DEFAULT_MAX_GRANT_SECONDS,
                agent_name: "coordinator".to_owned(),
                agent_label: "coordinator".to_owned(),
                outbound_enabled: true,
                ack_reaction: chat_runtime::ReactionSetting::Disabled,
                receipt_reaction: chat_runtime::ReactionSetting::Inherit,
                delivery_latency_reaction: Some(false),
                delivery_latency_test_override: false,
                reject_reaction: chat_runtime::ReactionSetting::Inherit,
                backend_configuration: None,
                outbound_command: None,
                reply_alias_range: None,
                slack_format: None,
                slack_format_by_channel: std::collections::BTreeMap::new(),
                long_markdown_route: false,
                relay_channels: Vec::new(),
                system_senders: Vec::new(),
                labels: None,
                reply_windows: None,
                command_only_replies: false,
            },
        )
        .expect("initialize state");
        let mut transport = Recording {
            bodies: Vec::new(),
            contexts: Vec::new(),
        };
        post_notice(
            &state,
            &mut transport,
            "[chat-bridge] now typing into new-agent, was old-agent; repointed by cl-test",
        );
        assert_eq!(transport.bodies.len(), 1, "{:?}", transport.bodies);
        assert!(
            transport.bodies[0]
                .starts_with("[agentctl chat bridge] NOTICE: _now typing into new-agent"),
            "{}",
            transport.bodies[0]
        );
        assert!(
            !transport.bodies[0].contains("[chat-bridge"),
            "{}",
            transport.bodies[0]
        );
        assert_eq!(
            transport.contexts,
            [chat_runtime::PostContext::bridge(
                chat_runtime::AuthorOrigin::RepointNotice
            )]
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A repoint reads the previous agent's queue through `PreviousQueue` over the owner loop's
    /// `CancellableDelivery`, so the loop's stop reaches the passes it runs too (#2768).
    #[test]
    fn the_previous_queue_says_when_the_loops_stop_is_set() {
        let root = std::env::temp_dir().join(format!("agentctl-rp-stop-{}", std::process::id()));
        crate::agent::create_private_directory(&root, "test state", false, true).expect("root");
        let client = HerdrClient::with_executable("direct", Path::new("/missing/herdr"))
            .expect("construct client");
        let manager = ManagedAgents::new(&client, &root.join("registry")).expect("manager");
        let stop = super::super::StopState::default();
        let inner = super::super::CancellableDelivery {
            manager: &manager,
            runtime: super::super::StopRuntime::new(&stop),
        };
        let previous = PreviousQueue {
            inner: &inner,
            manager: &manager,
        };
        assert!(!chat_runtime::CoordinatorDelivery::cancelled(&previous));
        stop.stop();
        assert!(chat_runtime::CoordinatorDelivery::cancelled(&previous));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_previous_queue_reads_a_stopped_agents_proof_from_its_archived_queue() {
        // #2615 chat-receipt-reaction-missing: a repoint away from a stopped
        // agent receipts only the prompt its archived queue proves admitted.
        // The newest archived queue holding a prompt answers for it, as its
        // state is read, so an older generation's proof receipts no bare or
        // failed filing of a newer one.
        let root = std::env::temp_dir().join(format!("agentctl-rp-proof-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        crate::agent::create_private_directory(&root, "test state", false, true).expect("root");
        let registry = root.join("registry");
        let file = |generation: &str, phase: &str, id: &str, verified: bool| {
            let queue = registry.join("archive").join(generation).join("queue");
            agent_queue::queue::prepare(&queue).expect("archived queue");
            let directory = queue.join(phase);
            let mut item = agent_queue::queue::plain_item(id, "a prompt");
            if verified {
                item["verified_submission"] = json!(true);
            }
            crate::agent::atomic_json(&directory.join(format!("{id}.json")), &item)
                .expect("archived prompt");
        };
        file("old-agent-100-1", "processed", "chat-proved", true);
        file("old-agent-100-1", "processed", "chat-shadowed", true);
        file("old-agent-200-1", "processed", "chat-shadowed", false);
        file("old-agent-200-1", "processed", "chat-bare", false);
        file("old-agent-200-1", "failed", "chat-failed", true);
        let client = HerdrClient::with_executable("direct", Path::new("/missing/herdr"))
            .expect("construct client");
        let manager = ManagedAgents::new(&client, &registry).expect("manager");
        let stop = super::super::StopState::default();
        let inner = super::super::CancellableDelivery {
            manager: &manager,
            runtime: super::super::StopRuntime::new(&stop),
        };
        let previous = PreviousQueue {
            inner: &inner,
            manager: &manager,
        };
        use chat_runtime::CoordinatorDelivery as _;
        assert_eq!(
            previous
                .message_state("old-agent", "chat-proved")
                .expect("state"),
            Some(QueueMessageState::Processed)
        );
        assert!(previous.verified_submission("old-agent", "chat-proved"));
        for id in ["chat-shadowed", "chat-bare", "chat-failed", "chat-absent"] {
            assert!(!previous.verified_submission("old-agent", id), "{id}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
