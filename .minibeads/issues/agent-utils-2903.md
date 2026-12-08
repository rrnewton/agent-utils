---
title: 'context-length-guardrails: bound long-lived lane cost from cached-input re-reads'
status: open
priority: 2
issue_type: feature
external_ref: gh-361
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-361 (open). A case study measured cached-input re-reads as the dominant cost of long-lived lanes. Lanes outlived the value of their context, and agent-side polling loops multiplied re-reads. The owner addendum says deterministic hub alarms should replace agent polling loops.

Disposition 2026-12-08: open. #2888 tick-hub one-shot alarms is absent in this slot, so the alarm primitive cannot be assumed to land from here; confirm where it is filed before depending on it. #686 agent-turnover owns the deterministic handoff-and-replace part, and this issue must trigger that work rather than reimplement it. Decide whether the exact public meter figures from the case study may be quoted in this repository before adding them; they are omitted here pending that decision.

# Design

Guardrails on lane lifetime and context growth: measured per-lane cached-input accounting, thresholds that trigger compaction, handoff, or retirement, and hub-driven wake-ups (receipt landed, pull request merged, ticket admitted) replacing polling. The one-shot alarm primitive itself is tracked separately where #2888 tick-hub one-shot alarms is filed.

# Acceptance Criteria

- Per-lane cached-input cost is measured and reported.
- A lane crossing the configured threshold is compacted, handed off, or retired with the reason recorded, using #686 agent-turnover for handoff-and-replace.
- Polling loops named in the case study have hub-alarm replacements, once the alarm primitive is located or filed.
- The owner decision on public meter figures is recorded before any exact figures are quoted.
- Tests cover accounting, threshold action, and alarm wake-up.

# Notes

GitHub gh-361 (2026-11-27) with owner addendum comment.
