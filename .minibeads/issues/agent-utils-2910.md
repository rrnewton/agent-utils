---
title: 'publish-validation-receipts: publish and reconcile exact-commit GitHub validation receipts'
status: open
priority: 2
issue_type: feature
external_ref: gh-368
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub gh-368 (open). Publish a qualified local result on its SHA even before a pull request exists. Once an open pull request is at that SHA, publish the matching evidence comment and label with readback. Retry partial publication and redeployments from durable evidence, including after the source checkout has retired.

Disposition 2026-12-08: open, fenced from #2537 local-ci-hub-s4-writers-connectors. That issue covers ledger append, the spool, and the git publish connector; this issue is only the GitHub receipt publication surface over durable evidence, not a second ledger or connector.

# Design

A publisher over durable hub evidence: commit-status publication keyed by exact context with visibility probing and deduplication, pull-request comment and label publication with readback verification, and a retry queue for unresolved evidence that survives checkout retirement.

# Acceptance Criteria

- A qualified result publishes on its SHA with no pull request present.
- With an open pull request at the SHA, comment and label publish and are read back.
- Partial publication retries from durable evidence after the checkout retires; duplicate posts are deduplicated by exact context.
- Tests cover pre-pull-request, pull-request-present, partial failure, and retired-checkout retry.

# Notes

GitHub gh-368 (2026-12-01).
