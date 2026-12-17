---
title: 'shared-state-table-for-leases: leases get their own table in the shared toolchain, if the owner picks one'
status: open
priority: 1
issue_type: feature
labels:
- wrkslots
- disk
- needs-owner
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] The explicit subagent lifecycle proposal is on
hold for the owner, and its §12 is the part that reaches disk. Owner 265
asked why the wrkslots modeling didn't visibly improve anything, and the
retrospective's answer is that the models were hand transcriptions: the TLA+
specs haven't moved since November 23 while the CLI gained whole subsystems,
the gate skips the model check when a checksum-pinned jar is absent, and the
fuzz oracle accepts a wedge that explains itself. #2998
deterministic-resource-provisioning still says its invariants are "checkable,
in TLA+ or an equivalent", which would repeat the mistake with a new
scheduler if nobody says so now.

§12.2 doesn't ask for one mega-machine, and this issue shouldn't build one.
The lifecycle table owns assignment and record state; slot verdicts, ledger
outcomes and lease rungs enter as typed fact events with evidence. Leases get
their own table in the same format with the same toolchain, and the boundary
between tables is typed events rather than shared internals.

# Design

This waits for the owner's decision 9, because the format is the decision:
one table with generated types and two small interpreters, or a single
authority with the other edition refusing. The ledger narrows that question
in a useful way, since it's already a single writer and needs only one
interpreter, while wrkslots is the side-effect owner for lane disk in both
editions and needs whichever answer the owner picks. #1296 wrkslots TTL Rust
parity shouldn't land as a hand port in the meantime; a port is exactly the
transcription §12.1 indicts, and its acceptance criteria predate the guards
in #3166 anyway.

Every transition writes an append-only journal entry carrying the table hash,
expected version, the facts its guards saw, planned and completed effects and
an idempotency key. Intent is fsynced before effects, effects are idempotent
or reconcilable, and recovery finishes or rolls back from the entry itself
without re-running guards against a world that moved on. That has to subsume
#2998's claim and fence protocol rather than sit beside it: the fencing
generation, the side-effect owner's register and the absence proof are journal
content, and a second write-ahead format for the same act would be two
authorities. Wrkslots' existing create, finish and remove journals keep their
own readers until #3169 migrates them, with an older reader refusing a new
journal by name.

# Acceptance Criteria

- [ ] Leases, grants, claims and reclaim rungs run from one table, and no code outside the interpreter decides whether a transition may happen.
- [ ] Generated types carry the table hash, validation regenerates and requires an empty diff, and adding a state, event or guard breaks both editions until both implement it or refuse it by name from the table.
- [ ] A transition carries the version it read and refuses when that version moved, so two actors racing one lease produce one transition and one named refusal.
- [ ] Recovery from any enumerated crash point reaches a state the table allows, using the facts in the entry, and a stale decision gets superseded rather than silently re-decided.
- [ ] The lifecycle table and the lease table exchange typed events only. Neither imports the other's internals, and a parked lane's TTL reaches the reaper as a fact.
- [ ] #2998's design note loses its TLA+ wording in the same change, so the plan and the code don't describe different models.

# Notes

Blocked on the owner's decision 9, and on decisions 2 and 3 for how much code
may do without a coordinator and what the TTL defaults are. #3164 keeps its
transitions as data in the meantime, which is what makes waiting cheap.
Precedent to generalize: the team-restore driver, whose checker proves things
about the table the driver interprets.
