//! Tier0 status notices (#3131): finished turns and threshold idle
//! notices in one coalesced digest per recipient, released only to
//! an idle recipient, and revalidated before any drain can type the
//! queued copy. Calibration over 2.46 days found 242 of 259 digests
//! holding only these kinds and 42.3% of coordinator inbound gaps
//! reaching the one-minute quiet bound, so the 30-minute cap should
//! be the exception; telemetry records which gate fired.

use super::*;

/// One queued tier0 digest and the entries it rendered, so the next
/// pass can prove it still true before a drain types it.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(super) struct LiveTier0 {
    pub(super) message_id: String,
    pub(super) entries: Vec<PendingNotice>,
    pub(super) owed_since: f64,
    pub(super) gate: String,
}

/// Whether a notice is tier0, kind by kind. Errors, blocked,
/// approval, dead, `BLOCKED:` and idle escalations never sink; a
/// new kind must choose here rather than fall through.
pub(super) fn is_tier0(notice: &PendingNotice, options: &WatchAgentsOptions) -> bool {
    if !options.pacing.tier0 {
        return false;
    }
    match notice.kind {
        EpisodeKind::ChildDone => {
            notice.idle_level.unwrap_or(0) == 0 && !blocked_verdict(&notice.detail, options)
        }
        EpisodeKind::IdleNoVerdict => notice.idle_level.unwrap_or(0) == 0,
        EpisodeKind::Stuck(_)
        | EpisodeKind::ApprovalPrompt
        | EpisodeKind::ApiError
        | EpisodeKind::Stalled
        | EpisodeKind::Dead
        | EpisodeKind::TurnQueued
        | EpisodeKind::NoProgress
        | EpisodeKind::ToolBlocked
        | EpisodeKind::StreamSilent
        | EpisodeKind::OverExpected
        | EpisodeKind::Looping
        | EpisodeKind::BackgroundWait
        | EpisodeKind::UntimedTool
        | EpisodeKind::AutoInterrupt => false,
    }
}

/// Whether one queued entry still describes its subject: still
/// registered and observed idle or done, no input waiting for it,
/// no newer pending notice about it, and the same episode or
/// verdict in memory. A dispatch shows as pending input or work, a
/// stop as absence, and a replacement as a different episode.
fn entry_current(state: &WatchState, observations: &[Observation], entry: &PendingNotice) -> bool {
    let Some(observation) = observations.iter().find(|row| row.name == entry.agent) else {
        return false;
    };
    if !matches!(observation.status.as_str(), "idle" | "done") || observation.has_pending {
        return false;
    }
    if state
        .pending
        .iter()
        .any(|notice| notice.agent == entry.agent && notice.key() != entry.key())
    {
        return false;
    }
    let Some(memory) = state.agents.get(&entry.agent) else {
        return false;
    };
    memory
        .episode
        .as_ref()
        .is_some_and(|episode| episode.kind == entry.kind && episode.since == entry.since)
        || (entry.kind == EpisodeKind::ChildDone
            && memory
                .child_done_verdict
                .as_deref()
                .is_some_and(|verdict| same_verdict(verdict, &normalized_verdict(&entry.detail))))
}

/// Withdraw every queued tier0 copy this pass can't prove current,
/// before the pass drains any queue. Withdrawal takes the queue
/// lock in `cancel`, so it either sets the pending copy aside or
/// finds it inflight or typed and leaves that text alone. A copy
/// proved gone is simply forgotten.
pub(super) fn revalidate(
    state: &mut WatchState,
    notifier: &mut dyn Notifier,
    observations: &[Observation],
    options: &WatchAgentsOptions,
) {
    if options.check_only {
        return;
    }
    // A flush carries every still-valid entry, young ones included,
    // so invalid pending entries go here rather than into a digest.
    let probe = state.clone();
    state
        .pending
        .retain(|notice| !is_tier0(notice, options) || entry_current(&probe, observations, notice));
    let recipients: Vec<String> = state.tier0_live.keys().cloned().collect();
    for recipient in recipients {
        let Some(live) = state.tier0_live.get(&recipient).cloned() else {
            continue;
        };
        if notifier.notice_waiting(&recipient, &live.message_id) == Some(false) {
            state.tier0_live.remove(&recipient);
            continue;
        }
        let current: Vec<PendingNotice> = live
            .entries
            .iter()
            .filter(|entry| entry_current(state, observations, entry))
            .cloned()
            .collect();
        if current.len() == live.entries.len() {
            continue;
        }
        match notifier.withdraw(&recipient, &live.message_id) {
            Ok(outcome) => {
                state.tier0_live.remove(&recipient);
                // One stale subject mustn't lose the others. The flush
                // marked every entry notified, so nothing recreates a
                // still-current one; put it back when the outcome proves
                // the copy never typed. Inflight and too-late copies may
                // have reached the pane, so they restore nothing.
                if matches!(
                    outcome.as_str(),
                    "set_aside" | "already_cancelled" | "pending" | "unknown"
                ) {
                    for entry in current {
                        if !state
                            .pending
                            .iter()
                            .any(|notice| notice.key() == entry.key())
                        {
                            state.pending.push(entry);
                        }
                    }
                }
            }
            Err(error) => {
                log(format_args!(
                    "tier0 digest {} for {recipient} could not be withdrawn: {error}",
                    live.message_id
                ));
            }
        }
    }
}

/// Flush one coalesced tier0 digest per recipient whose oldest
/// still-valid entry opened the gate. The cap is this flush, never
/// a per-message timeout: quiet and cap both carry every valid
/// entry then pending, clear their timers by removing them, and
/// log the trigger, oldest age and entry count. Queue one digest per recipient whose gate
/// opened, after ordinary and urgent batches so they overtake it.
/// Entries stay pending while the recipient works or inbound is
/// recent; the queued copy carries a per-recipient supersede key,
/// so a replacement atomically sets an older pending copy aside
/// under the queue lock. Queueing is queue-only: the drain proves
/// the recipient idle again before typing.
pub(super) fn flush(
    state: &mut WatchState,
    notifier: &mut dyn Notifier,
    now: f64,
    options: &WatchAgentsOptions,
) -> Vec<BatchSend> {
    if !options.pacing.tier0 || options.check_only {
        return Vec::new();
    }
    let mut recipients: Vec<String> = Vec::new();
    // A parked hold keeps a notice out of the tier-0 digest and
    // out of its oldest-entry arithmetic, as it does a batch.
    for notice in state
        .pending
        .iter()
        .filter(|n| is_tier0(n, options) && !super::finished::notice_held(n, now))
    {
        let recipient = notice
            .recipient
            .clone()
            .unwrap_or_else(|| options.coordinator.clone());
        if !recipients.contains(&recipient) {
            recipients.push(recipient);
        }
    }
    let mut sends = Vec::new();
    for recipient in recipients {
        if state.tier0_live.contains_key(&recipient) {
            continue;
        }
        let entries: Vec<PendingNotice> = state
            .pending
            .iter()
            .filter(|notice| {
                is_tier0(notice, options)
                    && !super::finished::notice_held(notice, now)
                    && notice.recipient.as_deref().unwrap_or(&options.coordinator) == recipient
            })
            .cloned()
            .collect();
        let owed_since = entries
            .iter()
            .map(|notice| notice.due_at.unwrap_or(notice.since))
            .fold(f64::INFINITY, f64::min);
        let idle = state
            .agents
            .get(&recipient)
            .and_then(|memory| memory.last_status.as_deref())
            .is_some_and(|status| matches!(status, "idle" | "done"));
        let Some(gate) =
            options
                .pacing
                .tier0_gate(idle, notifier.last_inbound(&recipient), owed_since, now)
        else {
            continue;
        };
        let keys: Vec<String> = entries.iter().map(PendingNotice::key).collect();
        let message_id = format!(
            "agent-watch-tier0-{:016x}",
            stable_hash(&format!("{recipient}\n{}\n{now}", keys.join("\n")))
        );
        let lines = digest_lines(&entries, &[], now, options);
        let text = format!(
            "[agentctl daemon] {} agent(s) need attention:\n{}\nInspect with `agentctl status NAME` and `agentctl read NAME`.",
            lines.len(),
            lines.join("\n")
        );
        let supersede = format!("pacing-tier0:{recipient}");
        match notifier.notify_tier0_with_kind(
            SendKind::WatcherNotice,
            &recipient,
            &text,
            &message_id,
            owed_since,
            entries.len(),
            &supersede,
        ) {
            Ok(outcome) => {
                for notice in &entries {
                    mark_notified(state, notice, now);
                    if notice.kind == EpisodeKind::ChildDone && !notice.next.is_empty() {
                        if let Some(path) = options.landing_queue.as_deref() {
                            if let Err(error) = crate::landing_queue::release_after(
                                path,
                                &notice.agent,
                                &notice.key(),
                                now,
                            ) {
                                log(format_args!("landing queue: {error}"));
                            }
                        }
                    }
                }
                state.pending.retain(|notice| !keys.contains(&notice.key()));
                state.tier0_live.insert(
                    recipient.clone(),
                    LiveTier0 {
                        message_id: message_id.clone(),
                        entries,
                        owed_since,
                        gate: gate.to_owned(),
                    },
                );
                sends.push(BatchSend {
                    row: json!({"sent": true, "tier0": true, "gate": gate,
                        "message_id": message_id, "outcome": outcome,
                        "notices": keys.len(), "entry_count": keys.len(),
                        "oldest_age_seconds": now - owed_since, "recipient": recipient}),
                    sent: Some(SentDigest {
                        message_id,
                        recipient,
                        outcome,
                        keys,
                    }),
                });
            }
            Err(error) => sends.push(BatchSend {
                row: json!({"sent": false, "tier0": true, "recipient": recipient,
                    "reason": error.to_string(), "waiting": pending_count(state)}),
                sent: None,
            }),
        }
    }
    sends
}
