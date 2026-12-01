---
title: 'boot-receipt-message-per-revived-lead: every revived lead is told what restored it and what it missed'
status: open
priority: 2
issue_type: feature
assignee: mu-bootrecovery
created_at: 2026-12-01T08:20:08-05:00
updated_at: 2026-12-01T08:20:08-05:00
---

# Description

[watermelon-full-preview] After a reboot, every revived lead and coordinator gets ONE receipt message naming what restored it (unit restart, boot restore, or hand), when, from which boot, and what it missed — including how many of its queued inputs sit quarantined (see #2668 headless-wrapper-quarantines-inputs-on-crash-restart). On 2026-12-01 no lead was told anything: the shepherd's verdict message to the coordinator was itself quarantined by the crash loop, and its judge failed without the user certificate, leaving VERDICT UNKNOWN. The shepherd also posts a one-line verdict to the designated liaison recipient.

# Design

Leads are identified without any list in restore configuration (a pinned list parked lanes that morning): the registry's designated coordinator, plus any lane whose record carries `role: lead|coordinator`, set at start/adopt from the launch profile or a `--role` flag and shown in status. A missing flag means "not a lead", except for the designated coordinator.

The message is enqueued with `agentctl send --queue-only` under the idempotent id `receipt-<boot_id>-<lane>`, by the first restore run that revives the lead — so it goes out even when the restore later stops early (unit start timeout) and a retry finishes the rest. It carries that lead's unit restart count and harness exit count, plus its quarantined and stranded input counts (queue items set aside when restarted records were archived included); the full per-lane record of runs, units and scopes that died, by unit name, lives in the per-boot receipt of #2667 boot-recovery-agent-and-receipt, which this message names. Queue-only needs no user certificate and, once #2668 landing 1 is in, a crash-restart never quarantines it. The shepherd's one-line verdict uses the same queue-only path; its judge waits for the certificate as designed in #2667 boot-recovery-agent-and-receipt (event-driven watch, 24-hour cap), and the deterministic phase says "judge pending: no user cert" until then.

# Acceptance Criteria

- Each revived lead/coordinator receives exactly one receipt message per boot, across an interrupted restore and its retry (idempotent id, no duplicates); non-lead lanes receive none.
- The message names the relauncher (or "unknown"), the revive time, the boot id, and the missed-work counts; the quarantined-plus-stranded count matches the lane's queue state, and the unit restart / harness exit counts match unit and wrapper evidence.
- With the user certificate absent, the receipt message and the one-line verdict are still queued (judge-pending wording); neither is ever quarantined by a harness crash-restart.
- `role` is visible in status output and survives revive; clearing it takes the lane out of the receipt set from the next boot.

# Notes

With #2667 boot-recovery-agent-and-receipt (the per-boot receipt file this message summarizes). The role flag migration is additive: existing records without it behave as non-leads, designated coordinator excepted.
