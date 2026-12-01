---
title: 'headless-ack-deadline-quarantines-never-queued: a hung harness still eats one input per acknowledgement deadline'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T09:55:52-05:00
updated_at: 2026-12-01T09:55:52-05:00
---

# Description

[watermelon-full-preview] Split from the #2668 headless-wrapper-quarantines-inputs-on-crash-restart review. #2668 landing 1 fixed recovery after a harness EXIT: an input the harness never queued comes back when the transcript proves no turn began. The live-harness twin remains: in `check_ack_deadline`, an input with no `queued` acknowledgement within the deadline (after startup grace) is moved to `failed/` as `possibly_submitted` while the harness stays alive. A harness hung at startup — the 2026-12-01 missing-certificate shape when it hangs instead of exiting — therefore still consumes one queued input per acknowledgement deadline, and each is never replayed although the harness provably never queued it.

# Design

On the never-queued arm only (`queued_at: None` past grace plus deadline): do not quarantine. End the harness (the ordinary unexpected-exit path: reap, backoff, restart budget) leaving the item inflight; the restart settle then judges it like any crash — repended when the transcript proves no turn began, held when ambiguous, quarantined once at the next wrapper start. The queued-but-never-started arm (a `harness_queued_at` stamp exists) is unchanged: that proof is ambiguous and still quarantines. Killing a merely slow harness is bounded by the existing startup grace plus deadline, and by the restart budget; say so in the wrapper documentation.

# Acceptance Criteria

- Silent-harness fake (never acknowledges): the input survives the acknowledgement deadline — harness ended and restarted, item repended by the restart settle, delivered exactly once by a healthy generation; `failed/` stays empty for it. Red before the fix.
- Queued-but-idle fake: behavior unchanged (quarantined after the deadline, existing test stays green).
- A harness that queues late but inside grace plus deadline is never ended early (no new flake surface: condition/event waits only).
- The wrapper documentation names the new never-queued behavior.

# Notes

Same incident class as #2668 headless-wrapper-quarantines-inputs-on-crash-restart; sequenced after #2662 agentctl-revive-old-generation-pane-not-found and before #2667 boot-recovery-agent-and-receipt / #2669 boot-receipt-message-per-revived-lead.
