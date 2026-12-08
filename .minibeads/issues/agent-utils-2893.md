---
title: 'recovery-reconciler: bound restore diagnostics and reconcile desired agents outside the terminal server'
status: open
priority: 2
issue_type: task
external_ref: gh-333
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #333 (a bot account, open); an implementation existed as draft GitHub PR #335. Gaps: restore takes an unbounded exclusive lock including for --dry-run; dry-run waits the Herdr readiness interval instead of reporting absence; watch observes but never reconciles dead desired agents; owned panes at proven shells retain stale metadata. The healer also failed when its environment could not find Herdr, and the watcher reported zero probed agents after a registry layout migration.

Triage 2026-12-08: still open. Ownership sits beside #1414 team-restore-driver (open) and the closed #1559 restore-recovery-agent-plan: agree which component owns reconciliation before building, and do not add a second restorer. The draft GitHub PR #335 may no longer apply to current main, so check it before assuming it can be rebased.

# Design

Bounded restore probes and notices; watcher reconciliation of an explicit desired-team allowlist through the existing restore transaction (no second restorer), with health evidence and coordinator alerts; stale-metadata repair only with matching session, process, foreground and ownership evidence. GitHub PR #335 is a candidate implementation only if it still applies; otherwise implement against current main.

# Acceptance Criteria

- Dry-run reports current absence immediately and never parks behind a hung restore.
- The watcher repairs a dead desired agent through restore and records health evidence.
- Stale metadata repairs only on full identity evidence.
- Tests cover bounded probes, reconciliation, and refusal cases.

# Notes

GitHub #333 (a bot account, 2026-11-16); GitHub PR #335 (the owner, draft) was the candidate implementation, and GitHub PR #338 stacked on GitHub PR #335. Related: GitHub #370, GitHub #354, GitHub #355, #1414 and #1559 (closed).
