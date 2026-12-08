---
title: 'shared-host-admission: one broad-validation grant across hub runs, gates and maintenance'
status: open
priority: 2
issue_type: feature
external_ref: gh-366
labels:
- needs-owner
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

BLOCKED. Filed from GitHub gh-366 (open). Host admission is split across consumers: the hub counts runs under its own lock, gates admit against their own declaration, and reclamation cannot see queued or running grants. Needed: one broad-validation grant across the user's clones and launchers, landing waiters ahead of nightly work, a bounded reservation tied to checkout and commit for pre-gate handoff, and stale-grant recovery. Free space must be measured on the destination volume when checkout storage differs from hub state.

Disposition 2026-12-08: open but BLOCKED on the #293 host-admission owner decision (whether to land the shared host resource-admission core at all). Reconcile #2159 gate-shared-host-admission-declaration, #2653 gate-outside-booking-drop-files, and #2565 local-ci-hub-s5-run-engine first, so this does not become a fourth admission authority beside the gate declaration, the outside-booking drop files, and hub admission. Do not implement before that decision and reconciliation are recorded.

# Design

A shared admission declaration and grant ledger every launcher (hub, gate, maintenance) reads and writes, with priority (landing ahead of nightly), bounded checkout-and-commit reservations, stale-grant recovery by proven-dead holder, and destination-volume space accounting.

# Acceptance Criteria

- The #293 host-admission owner decision is recorded, with the reconciliation against #2159 gate-shared-host-admission-declaration, #2653 gate-outside-booking-drop-files, and #2565 local-ci-hub-s5-run-engine.
- Hub runs, gates and reclamation observe the same grants; reclamation never takes space a live grant holds.
- A landing waiter is admitted ahead of queued nightly work.
- A stale grant from a proven-dead holder is recovered and the recovery recorded.
- Tests cover contention, priority, reservation expiry, and distinct destination volume.

# Notes

GitHub gh-366 (2026-12-01). Related: #1754 local-ci-hub-step1-host-limits (closed).
