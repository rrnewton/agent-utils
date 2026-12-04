---
title: 'wrkslots-create-heartbeat-churn: create''s lock-free validations restart on every unrelated heartbeat and refuse under many lanes'
status: open
priority: 2
issue_type: bug
assignee: unassigned
labels:
- wrkslots
- hot-host
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

An Eden-backed `wrkslots create` refused twice on 2026-12-02 (rc 3, `registry is busy ... each of the 5 lock-free validations`). About 50 lanes' heartbeats were changing the registry about once a minute, and the clone took minutes at load 325. Create validates registry state without the lock, retries five times, and any change anywhere restarts the validation. Heartbeats alone can therefore starve a create.

# Design

- Validate only what the create depends on (its slot name, the caps, its machine shard), not unrelated agents' heartbeat rows.
- Alternatively, hold a short create-intent lock that heartbeat writers respect.
- Each failed attempt names the file that changed.

# Acceptance Criteria

- A create succeeds while a test writer updates unrelated agents' heartbeats between every validation.
- A change to state the create does depend on still forces a retry, and after the limit a refusal that names the changed file.
- No new persisted field, or the reader-skew rule is followed.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. From another team's defect report. A related case: a validate launcher held the legacy root config lock for about 40 minutes.
