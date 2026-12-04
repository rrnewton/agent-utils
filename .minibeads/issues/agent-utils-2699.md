---
title: 'wrkslots-validate-remove-liveness-evidence-hot-host: validate-run removal judges host-wide same-UID process churn and can never pass on a hot host'
status: open
priority: 2
issue_type: bug
assignee: mu-edenreload
labels:
- wrkslots
- hot-host
created_at: 2026-12-03T20:13:00-05:00
updated_at: 2026-12-03T20:13:00-05:00
---

# Description

Removing a validate-run checkout refused with `same-UID process evidence changed during three liveness attempts` on a quiet checkout (the other team's validate slot, 2026-12-01). The liveness check compares the set of every same-UID process on the host across its attempts. On a hot host that set always changes, so the removal can never pass. Owner rule 346 forbids exactly this kind of barrier: a check must pass on a hot host.

# Design

- Judge the checkout's own holders (the slot's recorded owner, its lock holders and the holder proofs wrkslots already uses), not host-wide same-UID churn.
- Real holders still fail closed, and the refusal names them.
- No new wall-clock verdict.

# Acceptance Criteria

- With unrelated same-UID processes starting and exiting between every attempt (an injected process-set reader that changes each time), removing an idle validate checkout succeeds.
- A checkout that has a real holder still refuses and names the holder.
- The existing removal tests pass unchanged.

# Notes

Reserved by coordb for this slug; the number is from coordb. Filed 2026-12-03 by cl-flaketriage in the reserved-number batch. Staffed with mu-edenreload, after #2694. Related: #2694, owner rule 346.
