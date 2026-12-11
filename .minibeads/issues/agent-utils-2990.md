---
title: 'agentctl-idle-measurement: deterministic turn-end idle time and timeline'
status: closed
priority: 1
issue_type: feature
labels:
- agentctl
- watcher
created_at: 2026-12-11T22:00:00+00:00
updated_at: 2026-12-11T22:00:00+00:00
---

# Description

Agent idle time is not measured today. The tabs `idle_seconds` field only
records how long a pane has been a bare shell or an orphan tab has been
seen, so a live fleet measured `idle_seconds: null` for 121 of 121 tabs.
Status and list have no turn-end clock. The watcher therefore times most
interactive idle episodes from the first pass that sees them, not from when
the turn actually ended, and it has no age-based escalation or over-24-hour
red alert.

Measure idleness deterministically from harness turn ends. Every agent and
tab row carries the fields, with explicit nulls where no trustworthy turn
end exists. Never fabricate a clock from creation time, last output, file
modification time, screen stillness, or cloud activity whose turn semantics
are not established.

# Design

- Transcript activity records the newest turn end, its outcome, whether a
  turn is open, and the turn ends visible in the bounded transcript tail.
  Claude Code uses main-chain turn duration and API-error ends; Codex uses
  task complete/aborted; Muse uses every run terminal. Headless uses its
  exact `turn.completed` event log. Agy, unknown TUIs, and cloud report
  null turn-end/idle until a trustworthy signal exists.
- One pure measurement function takes an injected `now`. `idle_seconds` is
  `max(0, now - last_turn_end_at)` only when no turn, request, or foreground
  tool is open and live status is idle/done (or the headless wrapper is
  idle). Historical `last_turn_end_at` may remain present while working;
  `idle_seconds` is null then.
- Status and list emit `last_turn_end_at`, `last_turn_end_outcome`,
  `idle_seconds`, and `idle_source`. Registry-only `--no-probe` rows leave
  them null. Tabs join measurement only by verified row owner; splits,
  duplicates, unclaimed, and orphan rows do not inherit an agent clock.
  Legacy bare-shell and orphan clocks stay distinguishable by source and
  never enter agent idle logic.
- `agentctl idle` is the queryable timeline: deterministic JSON rows for
  current measurement and visible turn ends, filterable by agent and time
  bounds, with a bounded limit. Interactive transcripts and headless event
  logs remain the sources; no new persisted timeline database is added.
- Watch-agents times idle and child-done episodes from the current turn end
  when present, falling back to existing first-seen behavior only where no
  turn end exists. Warnings escalate to the nearest reachable manager at
  the configured idle threshold, 4 hours, and 12 hours; over 24 hours is a
  red alert. A new turn end is a new episode. Legacy notified episodes adopt
  the current end without duplicate notice.
- Standing agents are the explicit idle-warning exception. Pinned or
  thread-pinned alone is not an exception: pinning is display/ordering
  classification, while standing records that idleness is expected.
  Coordinator, paused, mid-move, pending-input, background-work, and other
  existing watcher exemptions keep their meanings.
- Start-time management must not silently lose a lieutenant. Allow an
  explicit manager where the existing proof rules permit it, and warn when
  detected creation ancestry and the recorded `managed_by` edge disagree or
  when no edge can be proved. Do not trust an unauthenticated environment
  name as proof.
- Persisted-format analysis: no new agent-record field and no new watcher
  episode kind. Any watcher episode additions are optional defaulted fields;
  older readers ignore them, and an unknown episode kind is never emitted
  because older watchers would lose all episode memory on parse failure.
- The tab ordering heuristic from owner reply 488 is not discoverable in the
  repository and is not silently invented here. Idle time does not enter the
  shared tab ordering key, because that would churn tabs every pass. If the
  heuristic is supplied, it needs a follow-up that updates tabs, list, tree,
  Python mirror, differential tests, and guides together.

# Acceptance Criteria

- Per-harness fixtures cover complete, aborted/cancelled, failed, queued
  steer, sidechain, bookkeeping after end, prompt/output after end,
  truncated tails, and same-timestamp ordering.
- Status, list, tabs, and `agentctl idle` agree on measurement and source;
  verified-owner, split, duplicate, unclaimed, and orphan tab joins are
  tested.
- Watcher fake-clock tests prove due-at-end-plus-threshold, 4-hour and
  12-hour escalation, over-24-hour red alert, legacy notified adoption
  without duplicate, a short missed turn with a new end, standing versus
  pinned behavior, and lieutenant routing.
- Start tests prove explicit/proved manager recording and mismatch warning
  without trusting an unauthenticated name.
- No wall-clock verdict tests: injected clocks and synthetic fixtures only.
- Help, user guide, and harness support matrix describe the fields, nulls,
  timeline, warnings, and per-harness support in the same commit.
- Python edition parity is decided explicitly; no accidental divergence.

# Notes

Measured gap on 2026-12-11: `idle_seconds` null for 121 of 121 tabs.

Delivered as the measurement slice only: rows, tabs, and `agentctl idle`.
Escalating watcher warnings are #2995 agentctl-idle-warnings and the
start-time manager check is #2996 agentctl-start-managed-by, each gated
separately. Unknown clocks are null with `idle_source: "unknown"`. Python
rows carry unknown fields; measurement and `idle` are Rust-only.
