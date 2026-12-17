---
title: 'lease-migration-and-enforcement: legacy state drains in, then a timer may reclaim'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- disk
- ttl
- needs-owner
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] Everything before this issue is deliberately
unable to hurt a lane: a ledger against fake tokens, a planner that acts on
nothing, a custody proof with fixtures, a table and its checks. This is the
slice where existing slots, cache roots, scratch and journals meet the new
records, and where a reaper stops printing a plan. It waits for the owner's
lifecycle decisions and for shadow exit, because caps touching a real lane
before either one is how a scheduling design becomes an incident.

#2998 deterministic-resource-provisioning already specifies most of the
procedure in its slices 3 through 7, and #2814 wrkslots-image-reservations
says migration drains rather than moves. What's worth filing is the join, with
#3162 build-cache-admission's marginal floors and #2940
scratch-ttl-reservations' existing scratch named as state that has to land
somewhere rather than as afterthoughts.

# Design

Shadow comes first and tracks reality: each decision records the
counterfactual, then force-records actual occupancy even over budget, with
hooks bounded and fail-open in shadow only. Exit needs contention, lifecycle,
an independent inventory, meaningful samples with denominators and a defined
delay bar, and the report names every disagreement with current admission,
#3162's refusals included.

Legacy import writes grants at face value and never queues, under quiesce and
version fences that encode stage per project, so an old gate checkout and old
wrkslots in either edition refuse fresh, rerun and nested starts rather than
bypassing. An over-budget pool that import creates grants nothing new until it
drains; nobody revokes a grant to make the sum pretty. Existing cache roots
become attributed components where a lane proves them and encumbrances where
nobody can, existing scratch gets a purpose, owner and TTL or a blocked
finding, and old create, finish and remove journals finish under their own
readers instead of being translated mid-flight.

Only then may a timer run #3165's plan through #3166's proof, per-project
opt-in, report and alarm first, with every deletion a claimed intent and a
receipt. #3162's marginal section retires pool by pool as pools cover their
cache roots, and it stays wherever a cache base is still shared across
registries, since a ledger can't sum what it can't see. Floor protection
retires only when the writers-outside-reservations table empties.

# Acceptance Criteria

- [ ] Shadow runs at least a week, meets the exit criteria with denominators recorded, and no pool enforces before its own exit.
- [ ] Legacy import under quiesce and fence misses no lane, cache root or scratch entry started in the gaps, proven with old-reader fixtures for both editions.
- [ ] A drain rehearsal on synthetic dirty, orphan, idle and active trees loses no work: rescue refs read back, registrations outside retired trees byte-identical, worktrees removed by literal path only.
- [ ] The reaper's first live week is report-only beside the timer, then opt-in per project; a blocked candidate escalates to its holder and is never deleted to meet a byte target.
- [ ] Rollback turns enforcement off before any fence moves and leaves records, tokens and storage intact, and with the stage key absent behaviour is exactly today's.
- [ ] Status says per pool whether bytes are reserved in aggregate, marginal-only or quota-bounded, so nobody has to infer it from which config section exists.

# Notes

After the owner's decisions 2, 3 and 9, after #3167 and #3168, and after
#2814's substrate proofs for the pool in question. Enabling anything on a real
host stays an operator decision with that host's budgets, exactly as #3162
says for its own section; this issue shouldn't quietly become that sign-off.
