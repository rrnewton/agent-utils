---
title: 'wrkslots-remove-eden-lock-free-preparation: prepare Eden remove accounting without holding registry locks'
status: open
priority: 2
issue_type: task
labels:
- wrkslots
created_at: 2026-11-28T17:56:22-05:00
updated_at: 2026-11-28T17:56:22-05:00
---

# Description

After #2067, Eden remove still performs its recheck while holding the registry or mutation locks. That recheck can include store-sized Sapling work for a shared backing store, so one removal can block unrelated slot operations for longer than a constant-time lock hold should allow. Finish and capture-drafts were moved to lock-free gathering with an under-lock fingerprint check; remove needs the same treatment.

# Design

Prepare Eden remove accounting before taking the registry and mutation locks. Gather the checkout safety facts, ledger classification, related-candidate judgement, and landed-tip evidence lock-free; under the lock, compare only constant-time fingerprints of the record, ledger, checkout heads, and landed tips. If any fingerprint changed, refuse with a state-changed retry message instead of recomputing under the lock. Keep the existing remove semantics: a recorded handoff is required, discarded drafts stay discarded, own successors or descendants created after the handoff still refuse, unrelated sibling work does not, and removal never deletes commits from a shared backing store.

# Acceptance Criteria

- Eden remove gathers Sapling evidence before the registry and mutation locks; under-lock work is constant-time fingerprint comparison plus the final state write and storage removal steps that already require the lock.
- A state change between preparation and the locked commit refuses with a retryable state-changed message and removes nothing.
- Existing finish and remove accounting outcomes are unchanged for landed, open, discarded, hidden, and own-successor drafts.
- Tests cover a prepared remove, a stale preparation that refuses without recomputing under the lock, and an unrelated sibling draft created after the handoff.
- No new persisted record field, file, or event kind without a separate coordinator ruling.

# Notes

Follow-up split from #2067 wrkslots-eden-finish-shared-store. The current locked remove classification is retained until this preparation exists; the queries left under the lock in that interim path are draft-limited, present-wrapped, and chunked.
