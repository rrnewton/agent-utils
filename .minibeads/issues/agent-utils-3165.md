---
title: 'deterministic-leases-reaper-plan: every lease names its clock, and the reaper plans in one total order'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- disk
- ttl
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] Several clocks already decide when disk comes
back, and nobody can see them together. A queued request carries a renewable
lease (#2998 deterministic-resource-provisioning, six hours by default), a
claim carries a fifteen-minute deadline, a slot climbs the heartbeat ladder
in #1293 wrkslots-ttl-escalation-teardown, scratch expires under #2940
scratch-ttl-reservations, and a parked lane would carry a TTL if the
lifecycle proposal is approved. These aren't one TTL with five names. A queue
lease expiring drops a request nobody holds, while a slot past its teardown
rung may hold the only copy of some work, so a shared vocabulary has to keep
the consequences apart even where it shares the arithmetic.

The reclaim order in #2998 is already the right spine: expired scratch,
stopped caches, completed runs whose evidence copy is recorded, lanes past
the teardown rung through the existing path, then stop and report the
shortfall. What's missing is a report-only planner that reads every clock at
one injected instant and shows what a reaper would do, rung by rung, before
anyone lets it delete anything on a timer.

A planner doesn't need the owner's lifecycle decision, because it acts on
nothing. Automatic deletion does, along with the grace, TTL and timer
defaults that proposal leaves to the owner, so that half sits in #3169.

# Design

One lease record shape covers request, claim, slot, scratch, cache and run:
subject and generation, the authority that issued it, issued and renewed
instants, the deadline and the rung it has reached, who must act next, and
the evidence a later reclaim would need. Policy data carries every threshold,
per project where #1293 already says so, and no threshold becomes a literal
in the planner. Timers change what's visible and tell one holder; they don't
wake models by default.

The planner takes its instant as an argument and orders each rung totally,
by expiry or size and then by grant id, so two runs on the same state plan
identically. It reports reclaimable bytes beside never-reclaimable bytes,
names why each blocked candidate is blocked, and refuses to improvise past
the last rung. Admission never triggers reclaim synchronously, which keeps
deletion off the provisioning critical path and out of the ledger lock.

Existing roots #3162 build-cache-admission deliberately never gates appear
here as cache candidates only when their lane is stopped. A root that can't
be attributed to a lane is reported as unattributed, since guessing an owner
is how a reaper deletes somebody's warm cache mid-build.

# Acceptance Criteria

- [ ] `plan` at an injected instant lists every lease with its clock, rung, holder and bytes, and acts on nothing; identical state plans identically, byte for byte apart from the instant it was given.
- [ ] An unrenewed queue lease expires and a renewed one doesn't, a claim past its deadline is fencing rather than absent, and neither expiry releases provisioned disk.
- [ ] Live, held, occupied, dirty-unrescued and unverifiable lanes appear as blocked with exact reasons at every rung, never as candidates, and the plan stops at its byte target.
- [ ] Unattributed cache roots and unreadable scratch metadata are reported by name, neither silently kept forever nor silently scheduled for deletion.
- [ ] Tests inject the clock and liveness and count operations. No test waits on wall clock, and no fixture touches a live slot or a shared registry.

# Notes

Related: #2998 slice 6 (ordered reclaim), #1293 and #1296 (the ladder and
its stale Rust parity note, which predates the live/held guards), #2940
(scratch reaper), #3166 (the custody proof a candidate needs before it stops
being blocked). Report-only, so it can land before the owner's decision.
