---
title: 'headless-crash-loop-poison-input-held-lane: an input that crashes its harness is repended forever'
status: open
priority: 2
issue_type: bug
assignee: mu-bootrecovery
created_at: 2026-12-01T10:19:34-05:00
updated_at: 2026-12-01T10:19:34-05:00
---

# Description

[watermelon-full-preview] Follow-up from the #2668 headless-wrapper-quarantines-inputs-on-crash-restart re-review (its SHOULD 2). Landing 1 returns an input to its lane whenever the harness exited before queueing it and the transcript proves no turn began. But "exited before queueing" is not "never saw it": a harness can read the input and die handling it before any queued stamp or transcript turn exists (a serve host panicking on turn/start; a CLI harness crashing while parsing). Such a poison input is repended on every restart and wedges the agent forever — each new harness generation dies on the same input, and nothing behind it is ever delivered. There is deliberately no delivery-attempts cap in #2668 landing 1 (a long cert outage must not burn a cap either); this issue adds the distinguishing mechanism instead.

# Design

Deliver repends one at a time (already true: the next item is written only after the previous one started) and count, per written item, harness crashes that happen after the session opened and before that item queued or started. A crash with no input in flight does not count. After K such crashes for the same item (K named in code, covered by a test), move the item to a held lane instead of returning it to its pending lane, and emit an owner-visible event naming the item and the crash count. Held items are never delivered automatically; releasing one is an operator action (the queue surface of #2668 landing 2 lists them). Ordinary crash-loop backlogs (harness dying before session open, e.g. a missing certificate) never increment the counter and keep today's behavior.

# Acceptance Criteria

- Fake harness that opens its session, reads one named input and dies before queueing it, every generation: after K generations the item is in the held lane (not pending, not failed), the held event names it, and the following queued item is then delivered to a healthy generation.
- Fake harness dying before session open (the certificate shape): inputs keep repending and none is ever held, however many generations pass.
- An item that crashes its harness after queueing behaves exactly as today (held inflight, quarantined once at wrapper start); the counter does not double-count it.
- The counter survives wrapper restarts (persisted on the queue item), and a successful delivery of the same item clears the episode.

# Notes

Sequenced after #2662 agentctl-revive-old-generation-pane-not-found, with #2679 headless-ack-deadline-quarantines-never-queued. The held lane is new queue surface: coordinate its listing/release with #2668 landing 2 (agentctl queue list/show/replay).
