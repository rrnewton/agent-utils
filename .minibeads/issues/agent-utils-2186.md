---
title: 'wrkslots-eden-accounting-review6-followups: close the remaining Eden accounting lock and judgement gaps'
status: open
priority: 2
issue_type: task
labels:
- wrkslots
created_at: 2026-11-28T17:56:22-05:00
updated_at: 2026-11-28T17:56:22-05:00
---

# Description

The sixth cold review of #2067 landed the shared-store Eden finish fix and left several smaller gaps that were not blockers for that landing. Some fallback paths can still run Sapling work while a wrkslots lock is held, the remove recheck does not use the hidden-inclusive candidate reading everywhere it should, and two refusal and judgement behaviours lack direct tests. These gaps can make busy shared-store operations slower or harder to judge, but they do not reintroduce the original store-wide refusal.

# Design

Remove the remaining Sapling calls from locked fallback paths or bound them to the same lock-free gather and fingerprint pattern used by finish and capture-drafts. Make the remove recheck use the hidden-inclusive candidate reading consistently so hidden own work cannot be missed by a visibility difference. Add tests for both state-changed-while-gathered refusals, for finish and for capture-drafts, and add real-Sapling coverage for judging an unknown candidate and a disowned candidate in a scratch shared store. Keep every change attribution-only: no path strips, hides, prunes, unhides, or otherwise mutates commits in a shared backing store.

# Acceptance Criteria

- No locked fallback path performs store-sized Sapling work; any necessary fallback either gathers lock-free first or refuses with a retryable state-changed message.
- The remove recheck uses hidden-inclusive candidate evidence consistently with finish.
- Tests cover the finish state-changed refusal and the capture-drafts state-changed refusal.
- Real-Sapling tests in a scratch shared store cover judging an unknown candidate and judging a disowned candidate.
- No new persisted record field, file, or event kind without a separate coordinator ruling.

# Notes

Follow-up split from #2067 wrkslots-eden-finish-shared-store after its sixth cold review. The lock-free remove preparation itself is tracked separately in #2183 wrkslots-remove-eden-lock-free-preparation.
