---
title: 'wrkslots-lock-fetch: remove and recover do network work outside the registry locks'
status: open
priority: 2
issue_type: bug
external_ref: gh-237
created_at: 2026-12-08T13:00:00+00:00
updated_at: 2026-12-08T13:00:00+00:00
---

# Description

Filed from GitHub #237 and GitHub #239 (the owner, open). `wrkslots remove` salvage fetches submodules into a fresh object store while holding the run-population and config locks (one removal held the config lock 35+ minutes inside a fetch; another removal blocked validation entry for over 85 minutes). `recover-absent-*-rows` performs a full repository fetch per row while holding the lock (a 128-row plan took 6,390 s). Validation launches waiting on the lock time out.

Triage 2026-12-08: still open. Fence this from #1874 wrkslots-create-remove-long-config-holds, #1795 wrkslots-no-lock-budget-remove-holds-locks-through-salvage and #2735 wrkslots-absent-agent-plan-network before starting, so lock-hold, network-in-plan and fetch-under-lock work is not done twice or in conflicting order. The other GitHub source is recorded in Notes.

# Design

Move fetch work outside the locks: gather fetched objects into a scratch store unlocked, then re-verify generation, identity and fences cheaply under the locks and refuse or retry on change, keeping removal proof strength. Recover-absent fetches once per repository, not per row.

# Acceptance Criteria

- A forced-slow fetch during remove does not block validation entry beyond a stated bound.
- A slot changed during the unlocked fetch makes the locked re-check refuse.
- Recover-absent over many rows fetches once per repository.
- Tests cover slow fetch, changed-slot refusal, and multi-row recover.

# Notes

GitHub #237 and GitHub #239 (the owner, 2026-10-10); GitHub #239 is the other GitHub source for this issue. Related: remove-lock-hold-starves-validate (#1108, closed) shortened the census lock hold; the fetch half remains. GitHub #238 (seal left after busy-lock refusal) is addressed by the seal-liveness work in #1736 (eae2fbb4).
