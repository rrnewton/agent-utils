---
title: 'wrkslots-preserve-receipts-on-retire: preserve project receipts before a slot can retire'
status: open
priority: 2
issue_type: feature
external_ref: gh-364
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-364 (open). A checkout can be the only place with a qualifying log or a pending receipt. Before removal, recovery, or automatic retirement discards it, the project needs an opportunity to preserve the evidence or report a concrete reason to keep the slot.

Disposition 2026-12-08: open.

# Design

Retirement paths check for unpreserved project evidence (qualifying logs, pending receipts) in the slot. They either copy it to the project's evidence location under the existing fences or refuse with the concrete evidence named. Hub-owned run logs already have an external lifetime; this covers checkout-local evidence.

# Acceptance Criteria

- Retire, remove, and recover refuse or preserve when unpreserved qualifying evidence exists, naming it.
- Preserved evidence is byte-identical and located where the project reads it.
- Tests cover pending receipt, qualifying log, and already-preserved evidence.

# Notes

GitHub gh-364 (2026-12-01). Related: #1806 local-ci-hub-receipt-fields (closed).
