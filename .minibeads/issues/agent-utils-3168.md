---
title: 'lease-journal-fuzz-coverage: an in-repo explorer, every seam, and an oracle that demands progress'
status: open
priority: 1
issue_type: task
labels:
- wrkslots
- disk
- needs-owner
created_at: 2026-12-17T18:37:59Z
updated_at: 2026-12-17T18:37:59Z
---

# Description

[galaxy-preview mu-leases] The lifecycle proposal's §12.1 is mostly a list of
ways a check can look green while covering little, and lease work inherits
every one of them by default. Six interrupt points stood against 98 distinct
test seams. The fuzz oracle checked two things where its invariant list
promised seven, and an unloadable chain passed as long as a journal explained
it. Liveness assumed operator hand actions, so "one recover completes" meant
recover plus documented manual exits. Counterexamples weren't replayed
against real code, and #1830 through #1833 still ask for tests transcribing
their traces.

This issue is the checking half of #3167, filed separately because it can be
dropped quietly in a way a table can't. Owner 262 asked for substantial model
checking, state-machine fuzzing and crash injection, and the honest version of
that ask is a coverage rule rather than a soak somebody ran once in November.

# Design

An in-repo explorer enumerates the reachable graph from the same table the
interpreters run, with environment facts as bounded booleans and saturating
counters. There's no external jar and no skip-by-name, so a check that can't
run fails the gate. Safety covers the full graph; liveness runs under weak
fairness where only machine-guaranteed events are fair — an armed timer fires,
a queued event delivers or escalates — and everything a person might do is
unfair, since a state only a person noticing can leave is a counterexample.

Invariants are stated once in the table and read by the explorer, the fuzz
oracle and a report-only runtime assertion. For leases that list includes
#2998's properties: no pool exceeds sellable at commit, one non-terminal grant
per identity and one token per component, no side effect below its fence
register, provisioned disk released only by cancel, rollback, custody proof or
a reproducible-goods rung, and every answered grant durable before the answer.

Stateful fuzzing runs the real commands with a vocabulary generated from the
table's events, several actors on the same lease rather than disjoint slots,
and crash and fsync faults at every journal and effect boundary. After any
sequence the harness runs recovery and asserts progress to a legal state with
a holder. The same trace replays against both editions and the reference
interpreter, counterexamples serialize in one format, and a finding whose
trace isn't in the tree doesn't count as closed. Seeded broken tables guard
the guards: dropping a timer, a hold guard or a release proof must each make a
named check fail.

# Acceptance Criteria

- [ ] The gate fails when a transition, a guard refusal or a crash seam went unexercised, and the seam list is generated or checked against the code rather than hand-kept.
- [ ] Concurrent fuzz on shared subjects covers a stale caller paused just short of a reserve, a journal write and a subvolume creation, with the fence register refusing each one after absence was proven.
- [ ] An old-edition reader meeting a new journal refuses by name, and version-skew cases sit in the gated vocabulary rather than behind an opt-in flag.
- [ ] Bounds are state counts, never wall clock, so the checks pass on a hot machine; fast seeds gate and soaks record their seeds and results in the tree.
- [ ] Storage stops being present/deleted/absent where it matters: deleting and stale qgroups, encumbrance drift, a shrunk pool and late-returning bytes all appear as environment behaviour.
- [ ] The issue states what none of this proves. A guard can still misread a ledger or call a dead daemon healthy, and guards get fixtures of the thing they read.

# Notes

After #3167, and therefore after the owner's decision 9. Related: #2043
wrkslots-lifecycle-fuzz and #2167 (the wall-clock quarantine) as the cautionary
tale, #3166 for the custody cases the oracle must not excuse.
