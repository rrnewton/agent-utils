---
title: 'merge-queue-multi-team: label submission, heartbeat takeover, GitHub-backed queue state'
status: open
priority: 2
issue_type: feature
external_ref: gh-331
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #331 (the owner, open). A single landing team is a single point of failure: when its host died, validated pull requests piled up unlanded. Harden merge-queue for multi-team operation: exercise it on a real multi-PR backlog, label-based submission from any team, heartbeat takeover when a queue owner dies, and GitHub-backed queue state.

Triage 2026-12-08: still open. Label sync already exists (#798 merge-queue-serve-sync-label, closed), so build on it rather than re-adding label sync. Receipts and stats prerequisites are also delivered: #1049 merge-queue-unattested-receipts and #824 merge-queue-stats-backfill are both closed.

# Design

Submission by GitHub label any team can apply, reusing the existing label sync from #798; queue state durable in GitHub (labels and comments) so a second team can take over; heartbeat with bounded takeover when the owner goes silent. Other open items named in the original report, such as a green-batch overlap race, fold in only if still open when this starts; the closed receipts and stats work is not redone.

# Acceptance Criteria

- A backlog run reports throughput and failure modes against a slow validator.
- A pull request submitted by label from a second team lands through the queue.
- Owner death mid-queue is taken over within the heartbeat bound with no double-land.
- Tests cover takeover, label submission, and state reconstruction.

# Notes

GitHub #331 (the owner, 2026-11-16). Related: #798 (closed), #1049 (closed) and #824 (closed).
