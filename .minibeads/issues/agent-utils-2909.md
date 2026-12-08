---
title: 'receipt-scope-qualification: explicit scope and auditable failure dispositions for receipts'
status: open
priority: 2
issue_type: task
external_ref: gh-367
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-367 (open). Broad and engine-only proof must stay distinct. A relevant same-commit failure or unresolved run can withhold a receipt. A policy-approved infrastructure exception names the specific evidence and preserves the original record; it must never neutralize a red hosted run.

Disposition 2026-12-08: open.

# Design

Receipts carry an explicit scope (broad vs engine-only) and failure dispositions that record supersession explicitly: a correction supersedes a wrong fact with the original preserved, and any policy exception names its evidence. Qualification checks same-commit contradicting artifacts before issuing.

# Acceptance Criteria

- A receipt states its scope; engine-only proof never reads as broad proof.
- A same-commit red or unresolved run withholds the receipt.
- An exception record names its evidence and leaves the original record intact; a red hosted run is never neutralized.
- Tests cover each disposition and the supersession audit trail.

# Notes

GitHub gh-367 (2026-12-01). Related: #1806 local-ci-hub-receipt-fields (closed), #2480 local-ci-hub-s2-predicate-completion (closed); the qualified-rows view exists, and scope and disposition policy is the remaining gap.
