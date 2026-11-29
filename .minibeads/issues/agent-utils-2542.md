---
title: 'local-ci-hub-publish-poison-batch: one bad spool group refuses every group forever'
status: open
priority: 2
issue_type: task
assignee: mu-rustport
labels:
- local-ci-hub
- rust-primary
created_at: 2026-11-29T06:46:22-05:00
updated_at: 2026-11-29T06:46:22-05:00
---

# Description

Follow-up from the #2537 cold reviews. `ledger publish` is all-or-nothing across spool groups today: one permanently bad group (an unparseable batch, a conflicting event body for an already-published id, a shard already at the size ceiling) makes every publish run refuse before any group is committed, so healthy groups behind it never publish and never drain. Nothing is lost — the spool is retained — but one poison batch wedges publication for the whole deployment until an operator removes it by hand.

# Design

- Plan and validate per (team, host, month) group. A group that refuses is reported by name with its reason and its batches stay spooled; healthy groups in the same run still merge, commit, push, prove ancestry, and drain.
- A refusal that is not attributable to one group (checkout unusable, fetch failure, source-repository identity refusal) still refuses the whole run, as today.
- The publish report names refused groups distinctly from published and already-published counts, and the CLI exit stays nonzero while any group is refused, so automation cannot mistake a partial publish for a clean one.
- Drained-batch accounting stays exact: a refused group's batches are never moved to retained, and a healthy group's drain is unaffected by a refused sibling.

# Acceptance Criteria

- A spool holding one poison group and one healthy group publishes the healthy group exactly once and drains only its batches; the poison group remains spooled with a named refusal in the report.
- Re-running publish is idempotent: the healthy group is not duplicated, and the poison group refuses with the same name.
- Removing or repairing the poison batch lets a later publish drain it without operator action on any other group.
- Focused crate tests cover at least the conflicting-id and unparseable-batch shapes; the gate's selected checks pass.

# Notes

Number pre-assigned by the coordinator during the #2537 review rounds (2026-11-28/29). S4 lands without this: the current behavior is safe (nothing drains unproven) but not live-lock-free.
