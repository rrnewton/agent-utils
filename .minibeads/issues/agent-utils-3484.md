---
title: 'remote-lane-placement: a cloud lane carries the local disk contract (slot, lease, census, teardown), proved on a fake backend'
status: open
priority: 1
issue_type: task
assignee: cl-hosted
labels:
- agentctl
- disk
created_at: 2026-12-28T17:10:30+00:00
updated_at: 2026-12-28T17:10:30+00:00
---

# Description

`agentctl start --harness agentcloud` refuses `--slot`, creation returns before provisioning finishes, and `stop` halts the session without releasing the node, so a cloud lane has no slot, lease, census row or provable teardown, and disk pressure on a local host cannot shed work to fresh machines.

Build one placement adapter that keeps the one command and carries the local disk contract to a remote machine: a promptless session in a lane cgroup, a wait for a machine that is actually ready, a pinned build, a node-side contract and timer before any lane-created byte, the slot, then the delivery plan last; teardown by the node's reaper (quiesce, export with a rescue of unpushed work, delete, verify) with the census row kept until the reservation is confirmed gone.

This issue covers the first slice only: a fake backend compiled into tests, with no provisioning, no credential, no dispatch and no network. The identity opening stays the owner's, with its verbs and the three reads the design needs named in the note.

Design: `ai_docs/plans/2026-12-28-remote-lane-placement.md`. The interfaces it shares with #3485 backed-production-admission, #3486 exported-output-channel and #3487 antlir-output-routing are proposals awaiting those owners.

# Acceptance Criteria

- [ ] The design note is cold-reviewed READY, with its limits stated plainly.
- [ ] The fake-backend slice passes the tests the note lists: each refusal the adapter makes shown red first by disabling its one check, each backend fault handled, crash points exercised inside steps, the node reaper rebuilt from its own files before every tick, and nothing provisioned, probed or dispatched.
- [ ] The slice is compiled only under test, changes no shipped behaviour, and carries its version trailer.
- [ ] Slices 2 and 3 (the placement flag and record field, and a real backend) are filed separately once the owner opens the identity.
