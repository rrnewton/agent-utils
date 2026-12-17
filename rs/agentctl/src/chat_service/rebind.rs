//! `chat rebind-thread`: move one existing thread to a live agent safely (#3058
//! chat-rebind-thread). The durable journal and its application live in
//! [`crate::chat_runtime`]; this module shares the repoint queue and receipt
//! wrappers, wakes or stands in for the running service, and renders the JSON.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{json, Map, Value};

use crate::chat_runtime::{
    self, BridgeState, RebindApply, RebindArgs, RebindCaller, RebindOutcome, MAX_REBIND_LISTED,
};
use crate::subagents::{ManagedAgents, ManagedApi};

use super::repoint::{PreviousQueue, EXIT_PENDING, EXIT_REFUSED};
use super::{
    report_receipt_errors, service_log, AckQueue, BindCallerProof, ChatServiceError, CycleReport,
    NoteLog, TypingNotes, TypingWatch,
};

/// The datagram that tells a running service a rebind is waiting.
pub(super) const REBIND_WAKE: &str = "rebind";
const OUTCOME_POLL: Duration = Duration::from_millis(100);
const REQUEST_CLASSES: [&str; 8] = [
    "moved",
    "would_try_to_move",
    "adopted",
    "delivered_to_previous",
    "uncertain",
    "awaiting_reply_from_previous",
    "answered_or_closed",
    "left_granted_or_settled",
];

/// One `chat rebind-thread` invocation.
pub(crate) struct RebindThreadOptions<'a> {
    pub(crate) thread_id: &'a str,
    pub(crate) channel_id: Option<&'a str>,
    pub(crate) root_message_id: Option<&'a str>,
    pub(crate) agent_name: &'a str,
    pub(crate) dry_run: bool,
    pub(crate) wait: Duration,
}

/// Apply the pending rebind of `state`, if any, through the archived-queue and
/// receipt wrappers a repoint uses, so a stopped agent's queue and a proved
/// prompt's receipt are read exactly as a delivery pass reads them.
pub(super) fn apply_pending<A: ManagedApi + ?Sized>(
    state: &BridgeState,
    manager: &ManagedAgents<'_, A>,
    delivery: &dyn chat_runtime::CoordinatorDelivery,
    applied_by: &str,
    receipts: Option<&Arc<AckQueue>>,
    try_locks: bool,
) -> Result<RebindApply, ChatServiceError> {
    if state.pending_rebind()?.is_none() {
        return Ok(RebindApply::None);
    }
    // Startup, a tick, and the command hold no decorated state, so the
    // bridge target's headless, receipt, and latency settings are read
    // here as startup reads them; a gone target keeps the pane rules.
    let headless = manager
        .is_headless(&state.config().agent_name)
        .unwrap_or(false);
    let cloud = manager
        .is_cloud(&state.config().agent_name)
        .unwrap_or(false);
    let configured = state
        .clone()
        .with_headless_target(headless)
        .with_receipt_when_started(headless || cloud)
        .with_latency_profile(Some(manager.registry().to_path_buf()), headless);
    let state = &configured;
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
    let applied = state.apply_pending_rebind(manager.registry(), &previous, applied_by, try_locks);
    let mut report = CycleReport::default();
    report_receipt_errors(&typing, &mut report);
    NoteLog::default().log(&report);
    let applied = applied?;
    if let RebindApply::Done(outcome) = &applied {
        match &outcome.refused {
            Some(reason) => service_log(format_args!(
                "agentctl: rebind of thread {} to {} refused: {reason}",
                outcome.thread_id, outcome.agent_name
            )),
            None => service_log(format_args!(
                "agentctl: thread {} rebound to {} ({} retained request(s) journaled)",
                outcome.thread_id,
                outcome.agent_name,
                outcome.requests.len()
            )),
        }
    }
    Ok(applied)
}

fn outcome_json(
    state: &BridgeState,
    outcome: &RebindOutcome,
    status: &str,
    service_running: bool,
    service_woken: bool,
) -> Value {
    let mut requests = Map::new();
    for class in REQUEST_CLASSES {
        let entries: Vec<_> = outcome
            .requests
            .iter()
            .filter(|entry| entry.outcome == class)
            .collect();
        requests.insert(
            class.to_owned(),
            json!({
                "count": entries.len(),
                "truncated": entries.len() > MAX_REBIND_LISTED,
                "entries": entries.iter().take(MAX_REBIND_LISTED).map(|entry| json!({
                    "key": entry.key,
                    "from_agent": entry.from_agent,
                    "code": entry.code,
                    "detail": entry.detail,
                })).collect::<Vec<_>>(),
            }),
        );
    }
    let (thread_notice, parent_notice) = if status == "dry_run" {
        ("would_queue".to_owned(), "would_queue".to_owned())
    } else {
        state.rebind_notice_states(outcome)
    };
    json!({
        "schema": "agentctl-chat-rebind-thread/v1",
        "status": status,
        "dry_run": status == "dry_run",
        "applied": status == "applied",
        "operation_id": outcome.operation_id,
        "as_of_millis": chat_runtime::unix_millis(),
        "channel_id": outcome.channel_id,
        "thread_id": outcome.thread_id,
        "root_message_id": outcome.root_message_id,
        "agent_name": outcome.agent_name,
        "old_stored_agent": outcome.old_stored_agent,
        "old_current_agent": outcome.old_current_agent,
        "old_resolution": outcome.old_resolution,
        "requested_by": outcome.requested_by,
        "requested_at_millis": outcome.requested_at_millis,
        "applied_at_millis": outcome.applied_at_millis,
        "applied_by": outcome.applied_by,
        "refused": outcome.refused,
        "new_opened_at_millis": outcome.new_opened_at_millis,
        "replaced_threads": outcome.replaced_threads,
        "requests": requests,
        "thread_notice": thread_notice,
        "parent_notice": parent_notice,
        "service_running": service_running,
        "service_woken": service_woken,
    })
}

fn refused_json(options: &RebindThreadOptions<'_>, reason: &str) -> Value {
    json!({
        "schema": "agentctl-chat-rebind-thread/v1",
        "status": "refused",
        "dry_run": options.dry_run,
        "applied": false,
        "as_of_millis": chat_runtime::unix_millis(),
        "thread_id": options.thread_id,
        "agent_name": options.agent_name,
        "refused": reason,
        "service_running": false,
        "service_woken": false,
    })
}

/// Run `chat rebind-thread`. A dry run plans only. An apply records or joins one
/// durable operation, then has it applied by the running service, woken and waited
/// for, or by this command under the runner lease. Exit 0 for a valid dry plan or
/// an applied rebind, 1 for a refusal, and 75 while the operation stays pending;
/// corrupt durable state is an error, as for a repoint.
pub(crate) fn rebind_thread<A: ManagedApi + ?Sized>(
    state_root: &Path,
    manager: &ManagedAgents<'_, A>,
    options: &RebindThreadOptions<'_>,
    proof: &BindCallerProof,
) -> Result<(Value, i32), ChatServiceError> {
    let state = BridgeState::inspect(state_root)?;
    let _gate = if options.dry_run {
        crate::chat_runtime::deregister::check_deregistration_fence(state_root)?;
        None
    } else {
        Some(state.begin_mutation()?)
    };
    let args = RebindArgs {
        thread_id: options.thread_id.to_owned(),
        channel_id: options.channel_id.map(str::to_owned),
        root_message_id: options.root_message_id.map(str::to_owned),
        agent_name: options.agent_name.to_owned(),
    };
    let caller = RebindCaller {
        unrestricted: proof.unrestricted(),
        label: proof.actor_label(),
    };
    if options.dry_run {
        let previous = PreviousQueue {
            inner: manager,
            manager,
        };
        return Ok(
            match state.plan_rebind(manager.registry(), &args, &caller, &previous)? {
                Ok(outcome) => (outcome_json(&state, &outcome, "dry_run", false, false), 0),
                Err(reason) => (refused_json(options, &reason), EXIT_REFUSED),
            },
        );
    }
    let operation_id = match state.request_rebind(manager.registry(), &args, &caller)? {
        Ok(operation_id) => operation_id,
        Err(reason) => return Ok((refused_json(options, &reason), EXIT_REFUSED)),
    };
    let deadline = Instant::now() + options.wait;
    let mut woken = false;
    let mut service = false;
    let mut deferred: Option<String> = None;
    let outcome = loop {
        if let Some(outcome) = state.rebind_outcome(&operation_id)? {
            break Some(outcome);
        }
        match state.acquire_runner_lease() {
            Ok(_lease) => {
                service = false;
                match apply_pending(&state, manager, manager, "command", None, false)? {
                    RebindApply::Deferred(reason) => deferred = Some(reason),
                    // Fall through to the deadline: an evicted outcome or a
                    // vanished journal must never busy-loop the command.
                    RebindApply::None | RebindApply::Done(_) => {}
                }
            }
            Err(_) => {
                service = true;
                if !woken {
                    woken = super::wake_service_with(state_root, REBIND_WAKE);
                }
            }
        }
        if Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(OUTCOME_POLL);
    };
    Ok(match outcome {
        Some(outcome) if outcome.refused.is_some() => (
            outcome_json(&state, &outcome, "refused", service, woken),
            EXIT_REFUSED,
        ),
        Some(outcome) => (outcome_json(&state, &outcome, "applied", service, woken), 0),
        None => (
            json!({
                "schema": "agentctl-chat-rebind-thread/v1",
                "status": "pending",
                "dry_run": false,
                "applied": false,
                "operation_id": operation_id,
                "as_of_millis": chat_runtime::unix_millis(),
                "thread_id": options.thread_id,
                "agent_name": options.agent_name,
                "pending": deferred.unwrap_or_else(|| format!(
                    "the running service has not applied the rebind within {}s; it \
                     applies it after its current pass, and at its next reconciliation \
                     or start; rerun this command to join the same operation",
                    options.wait.as_secs()
                )),
                "service_running": service,
                "service_woken": woken,
            }),
            EXIT_PENDING,
        ),
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    use super::super::{wake_service_with, ReplyWakeListener, REPLY_WAKE_SOCKET};
    use super::*;

    #[test]
    fn a_rebind_wake_ends_the_pass_like_a_repoint_wake() {
        let root = std::env::temp_dir().join(format!("agentctl-rb-wake-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        crate::agent::create_private_directory(&root, "test state", false, true).expect("root");
        let (sender, wakes) = mpsc::sync_channel(4);
        let flag = Arc::new(AtomicBool::new(false));
        let listener = ReplyWakeListener::bind(
            root.join(REPLY_WAKE_SOCKET),
            sender,
            None,
            Arc::default(),
            Arc::new(AtomicBool::new(false)),
            Arc::clone(&flag),
            Arc::default(),
        )
        .expect("bind the wake socket");
        assert!(wake_service_with(&root, REBIND_WAKE));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !flag.load(Ordering::SeqCst) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(flag.load(Ordering::SeqCst), "the rebind wake set the flag");
        assert!(wakes.try_recv().is_err(), "not taken for a reply");
        listener
            .stop(Instant::now() + Duration::from_secs(5))
            .expect("stop the listener");
        let _ = std::fs::remove_dir_all(&root);
    }
}
