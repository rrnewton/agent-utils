---
title: 'gates-run-outside-launcher-jail: gates launched by a jailed lane run their steps outside the launcher''s sandbox slice'
status: open
priority: 2
issue_type: task
assignee: unassigned
labels:
- gate
- dagrun
- security
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

gate.py and dagrun create their systemd-run scopes in `app.slice` and `dagrun.slice`. So every gate a jailed lane launches runs outside the agentic-identity launcher's jail, `3pai_sandbox.slice`.

# Design

- (1) Trial one booked gate with its scopes in the sandbox slice, or a child slice if CPU-quota nesting needs one. Record which steps break inside the jail: Git host fetches, sudo and setuid, user namespaces, build tools, and whether inner dagrun scopes still land in `dagrun.slice`.
- (2) If the trial is clean, a jailed caller's gates and dagrun runs default to the sandbox slice, the old path refuses or warns, and a test covers it.
- (3) If steps break, list them for the owner. Fix each step; never widen the jail.

# Acceptance Criteria

- The trial gate's steps and their slices are recorded, with each break named.
- If the trial is clean, a jailed caller's gate and dagrun scopes land in the sandbox slice, shown by a test that reads the scopes' slice property.
- No jail widening.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Unstaffed. The owner has been told. Related: #2734.
