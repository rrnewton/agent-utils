---
title: 'lease-salvage-custody-proof: rescue read back before bytes come back, whatever rung asked'
status: open
priority: 0
issue_type: feature
labels:
- wrkslots
- disk
- ttl
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] #1293 wrkslots-ttl-escalation-teardown says
refusals are impossible past the teardown rung, and two later P0 fixes say
otherwise. #1491 made teardown refuse a live owner and honour a hold, after
a consumer's working lane reached a scheduled teardown on heartbeat age
alone, and #1576 added occupancy and handoff gates the lifecycle model had
found missing. #2998 deterministic-resource-provisioning then wrote the same
rule from the other side: unverifiable is always leave. Those guards win, and
this issue records what "deterministic" means once they do.

It means the decision, the schedule and the receipt are deterministic, not
that a directory always disappears. Past the rung, code rescues what it can,
proves custody or names the exact fact it couldn't prove, and escalates a
blocked slot to a named holder instead of letting it age quietly. A slot
that stays is a finding with an owner, which is the leak #1293 actually
complained about: 91 of 130 audited slots lacked a scheduled finisher.

# Design

One custody proof serves every caller that wants bytes back from anything
that ever held work — TTL teardown, ledger reclaim, migration drain and
ordinary removal alike. It requires the owner released or proven dead, no
hold, a generation match, dirty and unpushed state rescued and read back,
ignored evidence archived or explicitly discarded, the handoff read or
absent, and the scope proven absent or empty. Slow Git and bundle work runs
outside the registry locks, with every guard rechecked under them before the
commit, because an owner can come back while a bundle is being written.

Rescue reuses the existing salvage machinery rather than a parallel path:
dated rescue refs for unpushed branches, detached heads, stashes, nested
worktrees and private submodule commits, uncommitted changes as a WIP commit,
and a verified local bundle when pushing fails. Read back is the part that
matters. A rescue nobody verified is a hope, and a partial receipt from an
interrupted removal must not wedge every retry. An optional hook may decide
how to rescue and never whether, with a failure or timeout falling back to
the code-based names.

Release completes only on proof that the bytes returned, qgroup gone or zero
where #2814 wrkslots-image-reservations owns the storage. Expiry, orphaning,
a reboot and reconciliation alone never release provisioned disk.

# Acceptance Criteria

- [ ] A dead, unheld, unoccupied slot past the rung tears down after rescue, and its rescue refs or bundle read back with the commits they claim to hold.
- [ ] Live owner, hold, occupancy, unread handoff and unverifiable provenance each refuse by name, change nothing, and leave a blocked finding naming who must act.
- [ ] A guard that flips between the lock-free gather and the commit refuses at the recheck, and a partial salvage receipt resumes rather than wedging the retry.
- [ ] A failed push falls back to a verified bundle, a failed or absent hook falls back to deterministic names, and salvage never writes full-history bundles for a fully published slot.
- [ ] Ledger bytes count until release proof arrives, so a deleting qgroup can't be sold twice.
- [ ] Fixtures and scratch projects only, with injected clock and liveness. Each new test is shown red on main first.

# Notes

Related: #1293 (whose "refusals are impossible" line this amends in practice),
#1368 ttl-rescue-ref-namespace, #1491 and #1576 (the guards), #3165 (the
planner that names candidates), #3169 (letting a timer run this). The proof
and its fixtures don't wait for the owner's decision; scheduling them does.
